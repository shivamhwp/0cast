use anyhow::{anyhow, bail, Context, Result};
use bytes::{Buf, BytesMut};
use futures_util::StreamExt;
use prost::Message;
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme,
};
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{timeout, timeout_at, Instant},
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
    /// The TV is on its idle screen (ambient/backdrop), not in a real app
    pub idle_screen: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MediaStatus {
    pub player_state: String,
    pub current_time: f64,
    pub title: Option<String>,
    pub idle_reason: Option<String>,
    pub content_id: Option<String>,
    pub duration: Option<f64>,
    pub media_session_id: Option<i64>,
}

pub struct CastClient {
    stream: TlsStream<TcpStream>,
    /// Bytes read so far. A read that times out mid-frame resumes here instead of losing its place.
    buf: BytesMut,
    req_id: u64,
    connected_transports: Vec<String>,
}

impl CastClient {
    pub async fn connect(host: IpAddr, port: u16) -> Result<Self> {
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

        let server_name = ServerName::from(host);
        let stream = timeout(Duration::from_secs(8), connector.connect(server_name, tcp))
            .await
            .context("TLS handshake timed out")?
            .context("TLS handshake failed")?;

        let mut client = Self {
            stream,
            buf: BytesMut::new(),
            req_id: 0,
            connected_transports: Vec::new(),
        };
        client.send_connect(RECEIVER_ID).await?;
        Ok(client)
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

    fn take_frame(&mut self) -> Result<Option<CastMessage>> {
        let Some(header) = self.buf.first_chunk::<4>() else {
            return Ok(None);
        };
        let len = u32::from_be_bytes(*header) as usize;
        if len > 2 * 1024 * 1024 {
            bail!("Cast frame too large: {len}");
        }
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        self.buf.advance(4);
        Ok(Some(CastMessage::decode(self.buf.split_to(len))?))
    }

    /// Next non-heartbeat JSON message, or `None` once `wait` has passed. Answers PINGs itself.
    async fn recv_message(&mut self, wait: Duration) -> Result<Option<(String, Value)>> {
        let deadline = Instant::now() + wait;
        loop {
            while let Some(msg) = self.take_frame()? {
                let payload = msg.payload_utf8.unwrap_or_default();
                if msg.namespace == NS_HEARTBEAT {
                    if payload.contains("\"PING\"") {
                        self.send_json(RECEIVER_ID, NS_HEARTBEAT, &json!({"type": "PONG"}))
                            .await?;
                    }
                } else if let Ok(v) = serde_json::from_str::<Value>(&payload) {
                    debug!("RECV [{}] {}", msg.namespace, v);
                    return Ok(Some((msg.namespace, v)));
                }
            }
            match timeout_at(deadline, self.stream.read_buf(&mut self.buf)).await {
                Ok(Ok(0)) => bail!("TV closed the Cast connection"),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => return Ok(None),
            }
        }
    }

    /// Send a request and wait for the reply carrying its request id.
    async fn request(
        &mut self,
        dest: &str,
        ns: &str,
        mut payload: Value,
        wait: Duration,
    ) -> Result<Value> {
        self.req_id += 1;
        let id = self.req_id;
        let kind = payload["type"].as_str().unwrap_or("request").to_string();
        payload["requestId"] = json!(id);
        self.send_json(dest, ns, &payload).await?;
        let deadline = Instant::now() + wait;
        while let Some((got_ns, val)) = self.recv_message(deadline - Instant::now()).await? {
            if got_ns == ns && val["requestId"].as_u64() == Some(id) {
                return Ok(val);
            }
        }
        bail!("TV did not answer {kind}")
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

    pub async fn get_receiver_status(&mut self) -> Result<ReceiverStatus> {
        let val = self
            .request(
                RECEIVER_ID,
                NS_RECEIVER,
                json!({"type": "GET_STATUS"}),
                Duration::from_secs(6),
            )
            .await?;
        Ok(parse_receiver_status(&val))
    }

    pub async fn stop_app(&mut self, session_id: &str) -> Result<()> {
        self.request(
            RECEIVER_ID,
            NS_RECEIVER,
            json!({"type": "STOP", "sessionId": session_id}),
            Duration::from_secs(5),
        )
        .await?;
        Ok(())
    }

    /// Change volume level, mute, or both; `None` leaves that setting alone.
    pub async fn set_volume(&mut self, level: Option<f64>, muted: Option<bool>) -> Result<()> {
        let mut volume = json!({});
        if let Some(level) = level {
            volume["level"] = json!(level.clamp(0.0, 1.0));
        }
        if let Some(muted) = muted {
            volume["muted"] = json!(muted);
        }
        self.request(
            RECEIVER_ID,
            NS_RECEIVER,
            json!({"type": "SET_VOLUME", "volume": volume}),
            Duration::from_secs(5),
        )
        .await?;
        Ok(())
    }

    pub async fn launch_app(&mut self, app_id: &str) -> Result<ReceiverStatus> {
        self.send_json(
            RECEIVER_ID,
            NS_RECEIVER,
            &json!({"type": "LAUNCH", "appId": app_id, "requestId": 0}),
        )
        .await?;

        // The app can take several status updates to come up with a transport.
        let deadline = Instant::now() + Duration::from_secs(20);
        while let Some((ns, val)) = self.recv_message(deadline - Instant::now()).await? {
            if ns != NS_RECEIVER {
                continue;
            }
            if val["type"] == "LAUNCH_ERROR" {
                bail!("TV refused to launch the media player: {}", val["reason"]);
            }
            let st = parse_receiver_status(&val);
            if st.app_id.as_deref() == Some(app_id) && st.transport_id.is_some() {
                return Ok(st);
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
        self.req_id += 1;
        let id = self.req_id;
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

        let deadline = Instant::now() + Duration::from_secs(20);
        while let Some((ns, val)) = self.recv_message(deadline - Instant::now()).await? {
            if ns != NS_MEDIA {
                continue;
            }
            match val["type"].as_str() {
                Some("LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST")
                    if val["requestId"].as_u64() == Some(id) =>
                {
                    bail!(
                        "TV could not play this ({})",
                        val["type"].as_str().unwrap_or("")
                    );
                }
                Some("MEDIA_STATUS") => {
                    // The previous video can still report in here; only ours counts.
                    if let Some(ms) = parse_media_status(&val) {
                        let ours = ms.content_id.as_deref().is_none_or(|c| c == content_url);
                        if ours && ms.is_active() {
                            return Ok(ms);
                        }
                    }
                }
                _ => {}
            }
        }
        bail!("TV did not start playing within 20 seconds")
    }

    pub async fn get_media_status(&mut self, transport_id: &str) -> Result<Option<MediaStatus>> {
        self.media_request(transport_id, json!({"type": "GET_STATUS"}))
            .await
    }

    /// Send a media command (GET_STATUS, PAUSE, PLAY, SEEK) and return the resulting status.
    pub async fn media_request(
        &mut self,
        transport_id: &str,
        payload: Value,
    ) -> Result<Option<MediaStatus>> {
        self.send_connect(transport_id).await?;
        let val = self
            .request(transport_id, NS_MEDIA, payload, Duration::from_secs(6))
            .await?;
        if val["type"] != "MEDIA_STATUS" {
            bail!("TV rejected the command: {}", val["type"]);
        }
        Ok(parse_media_status(&val))
    }
}

impl MediaStatus {
    pub fn is_active(&self) -> bool {
        matches!(
            self.player_state.as_str(),
            "PLAYING" | "BUFFERING" | "PAUSED"
        )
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
            st.idle_screen = app["isIdleScreen"].as_bool().unwrap_or(false);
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
        content_id: entry["media"]["contentId"].as_str().map(String::from),
        duration: entry["media"]["duration"].as_f64().filter(|d| *d > 0.0),
        media_session_id: entry["mediaSessionId"].as_i64(),
    })
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscoveredDevice {
    pub ip: String,
    pub name: String,
    pub model: String,
}

/// This machine's address on the route to `dest`. Connecting a UDP socket sends nothing.
pub fn local_ip_towards(dest: IpAddr) -> Result<IpAddr> {
    let any: SocketAddr = if dest.is_ipv4() {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    };
    let sock = UdpSocket::bind(any)?;
    sock.connect((dest, 9))
        .with_context(|| format!("No network route to {dest}"))?;
    Ok(sock.local_addr()?.ip())
}

fn default_subnet() -> Result<String> {
    match local_ip_towards(Ipv4Addr::new(1, 1, 1, 1).into())? {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            Ok(format!("{a}.{b}.{c}"))
        }
        IpAddr::V6(_) => bail!("No IPv4 network found; pass --subnet"),
    }
}

/// Find Cast devices on `subnet` (e.g. "192.168.0"), or on this machine's own network.
pub async fn scan(subnet: Option<&str>) -> Result<Vec<DiscoveredDevice>> {
    let prefix = match subnet {
        Some(s) => s.trim_end_matches('.').to_string(),
        None => default_subnet()?,
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;

    // 64 at a time: macOS allows a process 256 open sockets by default.
    let mut found: Vec<(u8, DiscoveredDevice)> = futures_util::stream::iter(1..=254u8)
        .map(|host| {
            let ip = format!("{prefix}.{host}");
            let client = client.clone();
            async move { Some((host, probe(&client, ip).await?)) }
        })
        .buffer_unordered(64)
        .filter_map(|d| async move { d })
        .collect()
        .await;
    found.sort_by_key(|(host, _)| *host);
    Ok(found.into_iter().map(|(_, d)| d).collect())
}

async fn probe(client: &reqwest::Client, ip: String) -> Option<DiscoveredDevice> {
    timeout(
        Duration::from_millis(800),
        TcpStream::connect((ip.as_str(), 8009)),
    )
    .await
    .ok()?
    .ok()?;
    let info: Value = async {
        client
            .get(format!("http://{ip}:8008/setup/eureka_info"))
            .send()
            .await?
            .json()
            .await
    }
    .await
    .unwrap_or_default();
    Some(DiscoveredDevice {
        name: info["name"].as_str().unwrap_or("Cast device").to_string(),
        model: info["device_info"]["model_name"]
            .as_str()
            .unwrap_or("Chromecast / Android TV")
            .to_string(),
        ip,
    })
}

/// Turn `--tv` (an IP, part of a TV's name, or nothing) into an IP address.
pub async fn find_tv(wanted: Option<&str>) -> Result<IpAddr> {
    if let Some(ip) = wanted.and_then(|w| w.parse().ok()) {
        return Ok(ip);
    }
    let mut found = scan(None).await?;
    if let Some(name) = wanted {
        let name = name.to_lowercase();
        found.retain(|d| d.name.to_lowercase().contains(&name));
    }
    match found.as_slice() {
        [tv] => Ok(tv.ip.parse()?),
        [] => bail!("No matching TV answered on this network. Is it turned on?"),
        many => bail!(
            "More than one TV found, pick one with --tv: {}",
            many.iter()
                .map(|d| format!("{} ({})", d.name, d.ip))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Open the media player if nothing is on the TV, returning the new session's id.
pub async fn open_player_if_idle(cc: &mut CastClient) -> Result<Option<String>> {
    let st = cc.get_receiver_status().await?;
    if st.app_id.is_some() && !st.idle_screen {
        return Ok(None);
    }
    Ok(cc.launch_app(APP_DEFAULT_MEDIA_RECEIVER).await?.session_id)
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
