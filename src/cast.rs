use anyhow::{anyhow, bail, Context, Result};
use prost::Message;
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{client::TlsStream, TlsConnector};
use tracing::debug;

pub const APP_DEFAULT_MEDIA_RECEIVER: &str = "CC1AD845";
const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";
const SENDER_ID: &str = "sender-0";
const RECEIVER_ID: &str = "receiver-0";

#[derive(Clone, PartialEq, Message)]
struct CastMessage {
    #[prost(uint32, tag = "1")]
    protocol_version: u32,
    #[prost(string, tag = "2")]
    source_id: String,
    #[prost(string, tag = "3")]
    destination_id: String,
    #[prost(string, tag = "4")]
    namespace: String,
    #[prost(uint32, tag = "5")]
    payload_type: u32,
    #[prost(string, optional, tag = "6")]
    payload_utf8: Option<String>,
}

#[derive(Debug)]
struct NoCertVerify;

impl ServerCertVerifier for NoCertVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ED25519,
        ]
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReceiverStatus {
    pub app_id: Option<String>,
    pub display_name: Option<String>,
    pub transport_id: Option<String>,
    pub session_id: Option<String>,
    pub status_text: Option<String>,
    pub volume_level: Option<f64>,
    pub muted: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct MediaStatus {
    pub player_state: String,
    pub current_time: f64,
    pub title: Option<String>,
    pub idle_reason: Option<String>,
}

pub struct CastClient {
    stream: TlsStream<TcpStream>,
    req_id: u64,
    connected_transports: Vec<String>,
}

impl CastClient {
    pub async fn connect(host: &str, port: u16) -> Result<Self> {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("TLS protocol versions failed")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertVerify))
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(cfg));

        let tcp = timeout(Duration::from_secs(8), TcpStream::connect((host, port)))
            .await
            .context("TCP connect timed out")?
            .context("TCP connect failed")?;
        let _ = tcp.set_nodelay(true);

        let server_name = ServerName::try_from(host.to_string())
            .unwrap_or_else(|_| ServerName::try_from("chromecast.local").unwrap());
        let stream = timeout(Duration::from_secs(8), connector.connect(server_name, tcp))
            .await
            .context("TLS handshake timed out")?
            .context("TLS handshake failed")?;

        let mut client = Self {
            stream,
            req_id: 0,
            connected_transports: Vec::new(),
        };
        client.send_connect(RECEIVER_ID).await?;
        Ok(client)
    }

    fn next_id(&mut self) -> u64 {
        self.req_id += 1;
        self.req_id
    }

    async fn send_json(&mut self, dest: &str, ns: &str, payload: &Value) -> Result<()> {
        let msg = CastMessage {
            protocol_version: 0,
            source_id: SENDER_ID.to_string(),
            destination_id: dest.to_string(),
            namespace: ns.to_string(),
            payload_type: 0,
            payload_utf8: Some(payload.to_string()),
        };
        let encoded = msg.encode_to_vec();
        let len = (encoded.len() as u32).to_be_bytes();
        self.stream.write_all(&len).await?;
        self.stream.write_all(&encoded).await?;
        self.stream.flush().await?;
        Ok(())
    }

    async fn recv_message(&mut self, wait: Duration) -> Result<Option<(String, Value)>> {
        let mut len_buf = [0u8; 4];
        match timeout(wait, self.stream.read_exact(&mut len_buf)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => return Ok(None),
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > 2 * 1024 * 1024 {
            bail!("Cast frame too large: {len}");
        }
        let mut body = vec![0u8; len];
        timeout(wait, self.stream.read_exact(&mut body))
            .await
            .context("Timed out reading Cast frame body")??;

        let msg = CastMessage::decode(&body[..])?;
        if msg.namespace == NS_HEARTBEAT {
            if let Some(ref s) = msg.payload_utf8 {
                if s.contains("\"PING\"") {
                    let _ = self
                        .send_json(RECEIVER_ID, NS_HEARTBEAT, &json!({"type": "PONG"}))
                        .await;
                }
            }
            return Ok(None);
        }

        if let Some(s) = msg.payload_utf8 {
            if let Ok(v) = serde_json::from_str::<Value>(&s) {
                debug!("RECV [{}] {}", msg.namespace, v);
                return Ok(Some((msg.namespace, v)));
            }
        }
        Ok(None)
    }

    pub async fn send_connect(&mut self, dest: &str) -> Result<()> {
        if self.connected_transports.iter().any(|t| t == dest) {
            return Ok(());
        }
        self.send_json(dest, NS_CONNECTION, &json!({"type": "CONNECT"}))
            .await?;
        self.connected_transports.push(dest.to_string());
        Ok(())
    }

    pub async fn ping(&mut self) -> Result<()> {
        self.send_json(RECEIVER_ID, NS_HEARTBEAT, &json!({"type": "PING"}))
            .await
    }

    pub async fn drain_briefly(&mut self) -> Result<()> {
        for _ in 0..4 {
            match self.recv_message(Duration::from_millis(40)).await? {
                Some(_) => continue,
                None => break,
            }
        }
        Ok(())
    }

    pub async fn get_receiver_status(&mut self) -> Result<ReceiverStatus> {
        let id = self.next_id();
        self.send_json(
            RECEIVER_ID,
            NS_RECEIVER,
            &json!({"type": "GET_STATUS", "requestId": id}),
        )
        .await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let Some((ns, val)) = self.recv_message(rem).await? {
                if ns == NS_RECEIVER && val.get("type").and_then(|v| v.as_str()) == Some("RECEIVER_STATUS") {
                    return Ok(parse_receiver_status(&val));
                }
            }
        }
        bail!("Timed out waiting for RECEIVER_STATUS")
    }

    pub async fn stop_app(&mut self, session_id: &str) -> Result<()> {
        let id = self.next_id();
        self.send_json(
            RECEIVER_ID,
            NS_RECEIVER,
            &json!({"type": "STOP", "sessionId": session_id, "requestId": id}),
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(800)).await;
        Ok(())
    }

    pub async fn set_volume(&mut self, level: f64) -> Result<()> {
        let id = self.next_id();
        let clamped = level.clamp(0.0, 1.0);
        self.send_json(
            RECEIVER_ID,
            NS_RECEIVER,
            &json!({"type": "SET_VOLUME", "volume": {"level": clamped, "muted": false}, "requestId": id}),
        )
        .await
    }

    pub async fn launch_app(&mut self, app_id: &str) -> Result<ReceiverStatus> {
        let id = self.next_id();
        self.send_json(
            RECEIVER_ID,
            NS_RECEIVER,
            &json!({"type": "LAUNCH", "appId": app_id, "requestId": id}),
        )
        .await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let Some((ns, val)) = self.recv_message(rem).await? {
                if ns == NS_RECEIVER && val.get("type").and_then(|v| v.as_str()) == Some("RECEIVER_STATUS") {
                    let st = parse_receiver_status(&val);
                    if st.app_id.as_deref() == Some(app_id) && st.transport_id.is_some() {
                        return Ok(st);
                    }
                }
            }
        }
        bail!("Timed out launching Cast app {app_id}")
    }

    pub async fn load_media(
        &mut self,
        transport_id: &str,
        content_url: &str,
        content_type: &str,
        title: &str,
        is_live: bool,
    ) -> Result<MediaStatus> {
        self.send_connect(transport_id).await?;
        let id = self.next_id();
        let stream_type = if is_live { "LIVE" } else { "BUFFERED" };
        self.send_json(
            transport_id,
            NS_MEDIA,
            &json!({
                "type": "LOAD",
                "requestId": id,
                "autoplay": true,
                "media": {
                    "contentId": content_url,
                    "contentType": content_type,
                    "streamType": stream_type,
                    "metadata": {
                        "metadataType": 0,
                        "title": title
                    }
                }
            }),
        )
        .await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let Some((ns, val)) = self.recv_message(rem).await? {
                if ns == NS_MEDIA && val.get("type").and_then(|v| v.as_str()) == Some("MEDIA_STATUS") {
                    if let Some(ms) = parse_media_status(&val) {
                        if ms.player_state == "PLAYING" || ms.player_state == "BUFFERING" {
                            return Ok(ms);
                        }
                    }
                }
            }
        }
        bail!("Timed out waiting for MEDIA_STATUS after LOAD")
    }

    pub async fn get_media_status(&mut self, transport_id: &str) -> Result<Option<MediaStatus>> {
        self.send_connect(transport_id).await?;
        let id = self.next_id();
        self.send_json(
            transport_id,
            NS_MEDIA,
            &json!({"type": "GET_STATUS", "requestId": id}),
        )
        .await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let Some((ns, val)) = self.recv_message(rem).await? {
                if ns == NS_MEDIA && val.get("type").and_then(|v| v.as_str()) == Some("MEDIA_STATUS") {
                    return Ok(parse_media_status(&val));
                }
            }
        }
        Ok(None)
    }
}

fn parse_receiver_status(val: &Value) -> ReceiverStatus {
    let mut st = ReceiverStatus::default();
    if let Some(status) = val.get("status") {
        if let Some(vol) = status.get("volume") {
            st.volume_level = vol.get("level").and_then(|v| v.as_f64());
            st.muted = vol.get("muted").and_then(|v| v.as_bool());
        }
        if let Some(app) = status
            .get("applications")
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
        {
            st.app_id = app.get("appId").and_then(|v| v.as_str()).map(String::from);
            st.display_name = app
                .get("displayName")
                .and_then(|v| v.as_str())
                .map(String::from);
            st.transport_id = app
                .get("transportId")
                .and_then(|v| v.as_str())
                .map(String::from);
            st.session_id = app
                .get("sessionId")
                .and_then(|v| v.as_str())
                .map(String::from);
            st.status_text = app
                .get("statusText")
                .and_then(|v| v.as_str())
                .map(String::from);
        }
    }
    st
}

fn parse_media_status(val: &Value) -> Option<MediaStatus> {
    let entry = val.get("status")?.as_array()?.first()?;
    let player_state = entry
        .get("playerState")
        .and_then(|v| v.as_str())
        .unwrap_or("UNKNOWN")
        .to_string();
    let current_time = entry
        .get("currentTime")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let title = entry
        .get("media")
        .and_then(|m| m.get("metadata"))
        .and_then(|m| m.get("title"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let idle_reason = entry
        .get("idleReason")
        .and_then(|v| v.as_str())
        .map(String::from);
    Some(MediaStatus {
        player_state,
        current_time,
        title,
        idle_reason,
    })
}

#[derive(Debug, Clone)]
pub struct DiscoveredDevice {
    pub ip: String,
    pub name: String,
    pub model: String,
}

pub async fn scan_subnet(subnet_prefix: &str) -> Result<Vec<DiscoveredDevice>> {
    let prefix = subnet_prefix.trim_end_matches('.');
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(1200))
        .build()?;

    let mut handles = Vec::with_capacity(254);
    for host in 1..=254u8 {
        let ip = format!("{prefix}.{host}");
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            let addr = format!("{ip}:8009");
            if timeout(Duration::from_millis(250), TcpStream::connect(&addr))
                .await
                .ok()
                .and_then(|r| r.ok())
                .is_none()
            {
                return None;
            }
            let url = format!("http://{ip}:8008/setup/eureka_info");
            let (name, model) = match c.get(&url).send().await {
                Ok(r) if r.status().is_success() => match r.json::<Value>().await {
                    Ok(v) => {
                        let name = v
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("Cast Device")
                            .to_string();
                        let model = v
                            .get("device_info")
                            .and_then(|d| d.get("model_name"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("Chromecast / Android TV")
                            .to_string();
                        (name, model)
                    }
                    Err(_) => ("Cast Device".to_string(), "Unknown".to_string()),
                },
                _ => ("Cast Device".to_string(), "Unknown".to_string()),
            };
            Some(DiscoveredDevice { ip, name, model })
        }));
    }

    let mut found = Vec::new();
    for h in handles {
        if let Ok(Some(dev)) = h.await {
            found.push(dev);
        }
    }
    found.sort_by(|a, b| a.ip.cmp(&b.ip));
    Ok(found)
}

pub async fn ensure_media_receiver(cc: &mut CastClient) -> Result<String> {
    let st = cc.get_receiver_status().await?;
    if st.app_id.as_deref() == Some(APP_DEFAULT_MEDIA_RECEIVER) {
        if let Some(tid) = st.transport_id {
            return Ok(tid);
        }
    }
    if let Some(sid) = st.session_id {
        let _ = cc.stop_app(&sid).await;
    }
    let launched = cc.launch_app(APP_DEFAULT_MEDIA_RECEIVER).await?;
    launched
        .transport_id
        .ok_or_else(|| anyhow!("Default Media Receiver launched without transportId"))
}
