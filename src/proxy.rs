use crate::source::{ResolvedSource, SourceSpec};
use anyhow::Result;
use axum::{
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::Client;
use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{Notify, RwLock};
use tower_http::cors::{Any, CorsLayer};
use tracing::{debug, info, warn};

const MAX_CACHED_SEGS: usize = 24;
const TOKEN_REFRESH_SECS: u64 = 450; // 7.5 min (before Twitch ~10m expiry)

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub bind_addr: SocketAddr,
    pub public_base: String,
    pub window: usize,
    pub target_duration: u64,
    pub promote_prefetch: bool,
}

/// Chunked download buffer for a single `.ts` segment.
/// Writers push `Bytes` chunks as they arrive from CloudFront; `handle_segment` waits
/// until the download is done and serves the whole segment with an exact Content-Length.
struct SegmentBuffer {
    chunks: RwLock<Vec<Bytes>>,
    done: AtomicBool,
    failed: AtomicBool,
    notify: Notify,
}

impl SegmentBuffer {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            chunks: RwLock::new(Vec::with_capacity(32)),
            done: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            notify: Notify::new(),
        })
    }

    async fn push(&self, chunk: Bytes) {
        self.chunks.write().await.push(chunk);
        self.notify.notify_waiters();
    }

    fn finish(&self, ok: bool) {
        if !ok {
            self.failed.store(true, Ordering::Release);
        }
        self.done.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

pub struct ProxyState {
    client: Client,
    public_base: String,
    window: usize,
    target_duration: u64,
    promote_prefetch: bool,
    playlist: RwLock<Bytes>,
    segments: RwLock<HashMap<String, Arc<SegmentBuffer>>>,
    seg_order: RwLock<VecDeque<String>>,
    last_live_ms: AtomicU64,
    start_instant: Instant,
    pub m3u8_hits: AtomicU64,
    pub seg_hits: AtomicU64,
    local_file: Option<(PathBuf, String)>,
}

impl ProxyState {
    pub fn is_live_recent(&self, max_age_secs: u64) -> bool {
        let last = self.last_live_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        let now = self.start_instant.elapsed().as_millis() as u64;
        now.saturating_sub(last) < max_age_secs * 1000
    }

    fn mark_live(&self) {
        let now = self.start_instant.elapsed().as_millis() as u64;
        self.last_live_ms.store(now, Ordering::Relaxed);
    }

    async fn ensure_segment(self: &Arc<Self>, key: String, upstream_url: String) {
        {
            let map = self.segments.read().await;
            if map.contains_key(&key) {
                return;
            }
        }

        let buf = SegmentBuffer::new();
        {
            let mut map = self.segments.write().await;
            if map.contains_key(&key) {
                return;
            }
            map.insert(key.clone(), buf.clone());
        }
        {
            let mut order = self.seg_order.write().await;
            order.push_back(key.clone());
            while order.len() > MAX_CACHED_SEGS {
                if let Some(old_k) = order.pop_front() {
                    self.segments.write().await.remove(&old_k);
                }
            }
        }

        let client = self.client.clone();
        tokio::spawn(async move {
            match client
                .get(&upstream_url)
                .timeout(Duration::from_secs(10))
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    let mut stream = resp.bytes_stream();
                    let mut got_any = false;
                    while let Some(item) = stream.next().await {
                        match item {
                            Ok(chunk) if !chunk.is_empty() => {
                                got_any = true;
                                buf.push(chunk).await;
                            }
                            Ok(_) => {}
                            Err(e) => {
                                debug!("Segment {key} stream err: {e}");
                                buf.finish(false);
                                return;
                            }
                        }
                    }
                    buf.finish(got_any);
                }
                Ok(resp) => {
                    debug!("Segment {key} HTTP {}", resp.status());
                    buf.finish(false);
                }
                Err(e) => {
                    debug!("Segment {key} fetch err: {e}");
                    buf.finish(false);
                }
            }
        });
    }
}

pub async fn start_hls_proxy(
    client: Client,
    spec: SourceSpec,
    initial_playlist_url: String,
    cfg: ProxyConfig,
) -> Result<Arc<ProxyState>> {
    let state = Arc::new(ProxyState {
        client: client.clone(),
        public_base: cfg.public_base.trim_end_matches('/').to_string(),
        window: cfg.window.max(1),
        target_duration: cfg.target_duration.max(1),
        promote_prefetch: cfg.promote_prefetch,
        playlist: RwLock::new(Bytes::new()),
        segments: RwLock::new(HashMap::new()),
        seg_order: RwLock::new(VecDeque::new()),
        last_live_ms: AtomicU64::new(0),
        start_instant: Instant::now(),
        m3u8_hits: AtomicU64::new(0),
        seg_hits: AtomicU64::new(0),
        local_file: None,
    });

    // Spawn background playlist poller + segment prefetcher
    let pf_state = state.clone();
    tokio::spawn(async move {
        prefetcher_loop(pf_state, spec, initial_playlist_url).await;
    });

    spawn_http_server(cfg.bind_addr, state.clone()).await?;

    // Wait briefly for initial playlist warm-up
    for _ in 0..40 {
        if !state.playlist.read().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    Ok(state)
}

pub async fn start_file_server(
    client: Client,
    path: PathBuf,
    content_type: String,
    bind_addr: SocketAddr,
    public_base: String,
) -> Result<Arc<ProxyState>> {
    let state = Arc::new(ProxyState {
        client,
        public_base: public_base.trim_end_matches('/').to_string(),
        window: 2,
        target_duration: 1,
        promote_prefetch: false,
        playlist: RwLock::new(Bytes::new()),
        segments: RwLock::new(HashMap::new()),
        seg_order: RwLock::new(VecDeque::new()),
        last_live_ms: AtomicU64::new(1),
        start_instant: Instant::now(),
        m3u8_hits: AtomicU64::new(0),
        seg_hits: AtomicU64::new(0),
        local_file: Some((path, content_type)),
    });
    spawn_http_server(bind_addr, state.clone()).await?;
    Ok(state)
}

async fn spawn_http_server(bind_addr: SocketAddr, state: Arc<ProxyState>) -> Result<()> {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let app = Router::new()
        .route("/live.m3u8", get(handle_playlist))
        .route("/seg/{key}", get(handle_segment))
        .route("/file", get(handle_local_file))
        .layer(cors)
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    info!("0cast HTTP engine listening on http://{bind_addr} (TCP_NODELAY)");
    tokio::spawn(async move {
        if let Err(e) = axum::serve(NoDelayListener(listener), app).await {
            warn!("HTTP server exited: {e}");
        }
    });
    Ok(())
}

struct NoDelayListener(tokio::net::TcpListener);

impl axum::serve::Listener for NoDelayListener {
    type Io = tokio::net::TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    return (stream, addr);
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    }

    fn local_addr(&self) -> tokio::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

async fn prefetcher_loop(state: Arc<ProxyState>, spec: SourceSpec, initial_url: String) {
    let mut upstream_url = initial_url;
    let mut fetched_at = Instant::now();
    let mut fail_streak: u32 = 0;

    loop {
        if fetched_at.elapsed().as_secs() >= TOKEN_REFRESH_SECS || fail_streak >= 3 {
            match spec.resolve(&state.client).await {
                Ok(ResolvedSource::Hls { playlist_url, .. }) => {
                    upstream_url = playlist_url;
                    fetched_at = Instant::now();
                    fail_streak = 0;
                    info!("Proactively refreshed upstream LL-HLS session URL");
                }
                Ok(_) => {}
                Err(e) => {
                    debug!("Upstream refresh failed: {e:#}");
                }
            }
        }

        let poll_start = Instant::now();
        let mut poll_ok = false;
        match state
            .client
            .get(&upstream_url)
            .timeout(Duration::from_secs(4))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(body) = resp.text().await {
                    if body.contains("#EXTINF:") && !body.contains("#EXT-X-ENDLIST") {
                        if let Some((pl_bytes, segs)) = rewrite_playlist(
                            &body,
                            &state.public_base,
                            state.window,
                            state.target_duration,
                            state.promote_prefetch,
                        ) {
                            for (key, url) in segs {
                                state.ensure_segment(key, url).await;
                            }
                            *state.playlist.write().await = pl_bytes;
                            state.mark_live();
                            fail_streak = 0;
                            poll_ok = true;
                        }
                    } else {
                        fail_streak += 1;
                    }
                }
            }
            _ => {
                fail_streak += 1;
            }
        }

        let cadence = Duration::from_millis(300);
        let delay = if poll_ok {
            cadence.saturating_sub(poll_start.elapsed())
        } else {
            cadence
        };
        tokio::time::sleep(delay).await;
    }
}

fn rewrite_playlist(
    raw: &str,
    public_base: &str,
    window: usize,
    target_duration: u64,
    promote_prefetch: bool,
) -> Option<(Bytes, Vec<(String, String)>)> {
    let lines: Vec<&str> = raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let mut orig_seq: u64 = 0;
    let mut segments: Vec<(bool, String, String)> = Vec::new();
    let mut prefetches: Vec<String> = Vec::new();
    let mut pending_disc = false;

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            orig_seq = v.trim().parse().unwrap_or(0);
        } else if line == "#EXT-X-DISCONTINUITY" {
            pending_disc = true;
        } else if line.starts_with("#EXTINF:") {
            let mut j = i + 1;
            while j < lines.len() && lines[j].starts_with('#') {
                j += 1;
            }
            if j < lines.len() {
                segments.push((pending_disc, line.to_string(), lines[j].to_string()));
                pending_disc = false;
                i = j;
            }
        } else if let Some(p) = line.strip_prefix("#EXT-X-TWITCH-PREFETCH:") {
            prefetches.push(p.trim().to_string());
        }
        i += 1;
    }

    if segments.is_empty() {
        return None;
    }

    let drop_count = segments.len().saturating_sub(window);
    let mut kept = segments[drop_count..].to_vec();
    let new_seq = orig_seq + drop_count as u64;

    if promote_prefetch {
        if let Some(pf_url) = prefetches.first() {
            kept.push((false, "#EXTINF:2.000,live".to_string(), pf_url.clone()));
        }
    }

    let mut out = String::with_capacity(512);
    out.push_str(&format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{target_duration}\n#EXT-X-MEDIA-SEQUENCE:{new_seq}\n"
    ));

    let mut to_fetch = Vec::with_capacity(kept.len() + 1);
    for (idx, (disc, extinf, url)) in kept.into_iter().enumerate() {
        let seq = new_seq + idx as u64;
        let key = format!("{seq}.ts");
        if disc && idx > 0 {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        out.push_str(&extinf);
        out.push('\n');
        out.push_str(&format!("{public_base}/seg/{key}\n"));
        to_fetch.push((key, url));
    }

    // Pre-warm the next prefetch segment in RAM before it even enters the playlist
    if promote_prefetch {
        if let Some(next_pf) = prefetches.get(1) {
            let next_seq = new_seq + to_fetch.len() as u64;
            to_fetch.push((format!("{next_seq}.ts"), next_pf.clone()));
        }
    }

    Some((Bytes::from(out), to_fetch))
}

async fn handle_playlist(State(state): State<Arc<ProxyState>>) -> Response {
    let data = state.playlist.read().await.clone();
    if data.is_empty() {
        return (StatusCode::SERVICE_UNAVAILABLE, "Warming up").into_response();
    }
    state.m3u8_hits.fetch_add(1, Ordering::Relaxed);
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/vnd.apple.mpegurl"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store, no-cache"),
            ),
        ],
        data,
    )
        .into_response()
}

async fn handle_segment(
    State(state): State<Arc<ProxyState>>,
    Path(key): Path<String>,
) -> Response {
    state.seg_hits.fetch_add(1, Ordering::Relaxed);
    let buf = { state.segments.read().await.get(&key).cloned() };
    let Some(buf) = buf else {
        return (StatusCode::NOT_FOUND, "Segment expired").into_response();
    };

    // Wait for in-flight download to finish so we always send an exact Content-Length
    // (Android TV / Chromecast Default Media Receiver stalls on chunked TS without Content-Length).
    let deadline = Instant::now() + Duration::from_secs(6);
    while !buf.done.load(Ordering::Acquire) && Instant::now() < deadline {
        let _ = tokio::time::timeout(Duration::from_millis(250), buf.notify.notified()).await;
    }
    if !buf.done.load(Ordering::Acquire) {
        return (StatusCode::GATEWAY_TIMEOUT, "Segment download timed out").into_response();
    }

    if buf.failed.load(Ordering::Acquire) {
        return (StatusCode::BAD_GATEWAY, "Upstream segment failed").into_response();
    }

    let chunks = buf.chunks.read().await;
    let total_len: usize = chunks.iter().map(|c| c.len()).sum();
    if total_len == 0 {
        return (StatusCode::BAD_GATEWAY, "Empty segment").into_response();
    }
    let mut out = bytes::BytesMut::with_capacity(total_len);
    for c in chunks.iter() {
        out.extend_from_slice(c);
    }
    let payload = out.freeze();

    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t")),
            (
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&payload.len().to_string())
                    .unwrap_or(HeaderValue::from_static("0")),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=60"),
            ),
        ],
        payload,
    )
        .into_response()
}

async fn handle_local_file(State(state): State<Arc<ProxyState>>) -> Response {
    let Some((path, ct)) = &state.local_file else {
        return (StatusCode::NOT_FOUND, "No local file configured").into_response();
    };
    match tokio::fs::read(path).await {
        Ok(bytes) => (
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_str(ct).unwrap_or(HeaderValue::from_static("video/mp4")),
            )],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "File unreadable").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    const RAW: &str = r#"#EXTM3U
#EXT-X-VERSION:3
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:100
#EXTINF:2.000,live
https://cdn/100.ts
#EXTINF:2.000,live
https://cdn/101.ts
#EXTINF:2.000,live
https://cdn/102.ts
#EXTINF:2.000,live
https://cdn/103.ts
#EXT-X-TWITCH-PREFETCH:https://cdn/104.ts
"#;

    #[test]
    fn rewrites_and_promotes_prefetch() {
        let (pl, segs) = rewrite_playlist(RAW, "http://192.168.0.15:8787", 2, 1, true).unwrap();
        let text = String::from_utf8(pl.to_vec()).unwrap();
        assert!(text.contains("#EXT-X-TARGETDURATION:1"));
        assert!(text.contains("#EXT-X-MEDIA-SEQUENCE:102"));
        assert!(text.contains("http://192.168.0.15:8787/seg/102.ts"));
        assert!(text.contains("http://192.168.0.15:8787/seg/103.ts"));
        assert!(text.contains("http://192.168.0.15:8787/seg/104.ts"));
        assert_eq!(segs.len(), 3);
    }

    #[test]
    fn play_defaults_keep_three_completed_segments() {
        let cli = crate::Cli::parse_from(["0cast", "play", "somechannel", "--tv", "192.168.0.2"]);
        let crate::Commands::Play {
            window,
            target_duration,
            prefetch,
            ..
        } = cli.command
        else {
            panic!("expected play command");
        };
        let (pl, segs) =
            rewrite_playlist(RAW, "http://lan:8787", window, target_duration, prefetch).unwrap();
        let text = String::from_utf8(pl.to_vec()).unwrap();
        assert!(text.contains("#EXT-X-TARGETDURATION:2"));
        assert!(text.contains("#EXT-X-MEDIA-SEQUENCE:101"));
        let keys: Vec<&str> = segs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["101.ts", "102.ts", "103.ts"]);
        assert!(!text.contains("104") && !segs.iter().any(|(_, u)| u.contains("104")));
    }
}
