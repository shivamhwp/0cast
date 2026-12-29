use crate::source::{pick_variant, ResolvedSource, SourceSpec};
use anyhow::{bail, Context, Result};
use axum::{
    body::Body,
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
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{Notify, RwLock};
use tokio::task::JoinSet;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, Command},
};
use tower_http::{
    cors::{Any, CorsLayer},
    services::ServeFile,
};
use tracing::{debug, info, warn};
use url::Url;

/// Finished segments to list. Players start three segments behind the newest one.
pub const SAFE_WINDOW: usize = 3;
const MAX_CACHED_SEGS: usize = 24;
/// Look the stream up again after this long without new video.
const STALE_SECS: u64 = 15;
/// Pause between lookups. Each new Twitch session starts with an ad, so never do it early.
const REFRESH_GAP: Duration = Duration::from_secs(10);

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
    url: String,
    chunks: RwLock<Vec<Bytes>>,
    done: AtomicBool,
    failed: AtomicBool,
    notify: Notify,
}

impl SegmentBuffer {
    fn new(url: &str) -> Arc<Self> {
        Arc::new(Self {
            url: url.to_string(),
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

/// A running proxy or file server. Dropping it stops the server and frees the port.
pub struct Server {
    pub state: Option<Arc<ProxyState>>,
    pub tasks: JoinSet<()>,
}

impl Server {
    /// Stop and wait for the port to be free, so the next cast can use it.
    pub async fn stop(mut self) {
        self.tasks.shutdown().await;
    }
}

pub struct ProxyState {
    client: Client,
    public_base: String,
    window: AtomicUsize,
    target_duration: u64,
    promote_prefetch: AtomicBool,
    playlist: RwLock<Bytes>,
    segments: RwLock<HashMap<String, Arc<SegmentBuffer>>>,
    seg_order: RwLock<VecDeque<String>>,
    /// Number of the newest segment, usually one Twitch is still making
    newest_seq: AtomicU64,
    last_live_ms: AtomicU64,
    start_instant: Instant,
    pub m3u8_hits: AtomicU64,
    pub seg_hits: AtomicU64,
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

    /// Go back to a playlist with room to buffer, for a TV that can't keep up near the live edge.
    pub fn use_safe_window(&self) {
        self.window.store(SAFE_WINDOW, Ordering::Relaxed);
        self.promote_prefetch.store(false, Ordering::Relaxed);
    }

    fn mark_live(&self) {
        let now = self.start_instant.elapsed().as_millis() as u64;
        // 0 means never
        self.last_live_ms.store(now.max(1), Ordering::Relaxed);
    }

    async fn ensure_segment(self: &Arc<Self>, key: String, upstream_url: String) {
        // Fetch again if the last try failed, or if the guess at an upcoming segment was wrong.
        let is_current =
            |b: &Arc<SegmentBuffer>| b.url == upstream_url && !b.failed.load(Ordering::Acquire);
        if self.segments.read().await.get(&key).is_some_and(is_current) {
            return;
        }

        let buf = SegmentBuffer::new(&upstream_url);
        let replaced = self
            .segments
            .write()
            .await
            .insert(key.clone(), buf.clone())
            .is_some();
        if !replaced {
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
) -> Result<Server> {
    let state = Arc::new(ProxyState {
        client: client.clone(),
        public_base: cfg.public_base.trim_end_matches('/').to_string(),
        window: AtomicUsize::new(cfg.window.max(1)),
        target_duration: cfg.target_duration.max(1),
        promote_prefetch: AtomicBool::new(cfg.promote_prefetch),
        playlist: RwLock::new(Bytes::new()),
        segments: RwLock::new(HashMap::new()),
        seg_order: RwLock::new(VecDeque::new()),
        newest_seq: AtomicU64::new(0),
        last_live_ms: AtomicU64::new(0),
        start_instant: Instant::now(),
        m3u8_hits: AtomicU64::new(0),
        seg_hits: AtomicU64::new(0),
    });

    let app = Router::new()
        .route("/live.m3u8", get(handle_playlist))
        .route("/seg/{key}", get(handle_segment))
        .route("/live.mp4", get(handle_live_mp4))
        .with_state(state.clone());
    let mut tasks = spawn_http_server(cfg.bind_addr, app).await?;
    tasks.spawn(prefetcher_loop(state.clone(), spec, initial_playlist_url));

    for _ in 0..450 {
        if !state.playlist.read().await.is_empty() {
            return Ok(Server {
                state: Some(state),
                tasks,
            });
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    bail!("The stream did not send any video")
}

/// Serve one local file, with the Range support TVs need to start and seek MP4s.
pub async fn start_file_server(path: PathBuf, bind_addr: SocketAddr) -> Result<Server> {
    let app = Router::new().route_service("/file", ServeFile::new(path));
    Ok(Server {
        state: None,
        tasks: spawn_http_server(bind_addr, app).await?,
    })
}

pub async fn spawn_http_server(bind_addr: SocketAddr, app: Router) -> Result<JoinSet<()>> {
    let app = app.layer(
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any)
            .expose_headers(Any),
    );
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("Can't use {bind_addr}. Is another 0cast running?"))?;
    info!("0cast HTTP engine listening on http://{bind_addr} (TCP_NODELAY)");
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        if let Err(e) = axum::serve(NoDelayListener(listener), app).await {
            warn!("HTTP server exited: {e}");
        }
    });
    Ok(tasks)
}

/// How the TV should play an HLS URL.
#[derive(Debug, PartialEq)]
pub enum HlsPlan {
    /// Live MPEG-TS media playlist the proxy can serve
    Proxy(String),
    /// Anything the proxy can't rewrite: the TV loads it itself
    Direct { is_live: bool },
}

pub async fn plan_hls(client: &Client, url: &str, quality: &str) -> Result<HlsPlan> {
    let (url, body) = fetch_playlist(client, url).await?;
    if !body.contains("#EXT-X-STREAM-INF") {
        return Ok(plan_media_playlist(url, &body));
    }
    let variant = pick_variant(&body, quality).context("No playable quality in this stream")?;
    let (variant, media) = fetch_playlist(client, url.join(&variant)?.as_str()).await?;
    // Separate audio tracks live in the master playlist, so the TV needs that one.
    let split_audio = body
        .lines()
        .any(|l| l.starts_with("#EXT-X-MEDIA:") && l.contains("TYPE=AUDIO") && l.contains("URI="));
    if split_audio {
        return Ok(HlsPlan::Direct {
            is_live: !media.contains("#EXT-X-ENDLIST"),
        });
    }
    Ok(plan_media_playlist(variant, &media))
}

async fn fetch_playlist(client: &Client, url: &str) -> Result<(Url, String)> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .context("Could not open the stream")?;
    let url = resp.url().clone();
    let body = resp.text().await?;
    if !body.trim_start().starts_with("#EXTM3U") {
        bail!("This link is not an HLS stream");
    }
    Ok((url, body))
}

fn plan_media_playlist(url: Url, body: &str) -> HlsPlan {
    let is_live = !body.contains("#EXT-X-ENDLIST");
    let unsupported = body.lines().any(|l| {
        l.starts_with("#EXT-X-MAP")
            || l.starts_with("#EXT-X-BYTERANGE")
            || (l.starts_with("#EXT-X-KEY") && !l.contains("METHOD=NONE"))
    });
    if is_live && !unsupported {
        HlsPlan::Proxy(url.into())
    } else {
        HlsPlan::Direct { is_live }
    }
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

async fn prefetcher_loop(state: Arc<ProxyState>, spec: SourceSpec, mut upstream_url: String) {
    let mut timeline = Timeline::default();
    let mut refreshed_at = Instant::now();
    let mut fail_streak: u32 = 0;

    loop {
        let broken = fail_streak >= 3 || !state.is_live_recent(STALE_SECS);
        if broken && refreshed_at.elapsed() >= REFRESH_GAP {
            match refresh_url(&state.client, &spec).await {
                Ok(url) => {
                    upstream_url = url;
                    timeline.start_session();
                    info!("Stream dropped; reconnected");
                }
                Err(e) => debug!("Stream lookup failed: {e:#}"),
            }
            refreshed_at = Instant::now();
            fail_streak = 0;
        }

        let poll_start = Instant::now();
        let mut poll_ok = false;
        match fetch_playlist(&state.client, &upstream_url).await {
            Ok((base, body)) if !body.contains("#EXT-X-ENDLIST") => {
                let window = state.window.load(Ordering::Relaxed);
                let prefetch = state.promote_prefetch.load(Ordering::Relaxed);
                if timeline.update(&body, &base, window, prefetch) {
                    state.mark_live();
                }
                if let Some(newest) = timeline.newest_seq() {
                    state.newest_seq.store(newest, Ordering::Release);
                }
                for (key, url) in timeline.downloads() {
                    state.ensure_segment(key, url).await;
                }
                if !timeline.segments.is_empty() {
                    *state.playlist.write().await =
                        timeline.render(&state.public_base, state.target_duration);
                    fail_streak = 0;
                    poll_ok = true;
                }
            }
            _ => fail_streak += 1,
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

async fn refresh_url(client: &Client, spec: &SourceSpec) -> Result<String> {
    let ResolvedSource::Hls { playlist_url, .. } = spec.resolve(client).await? else {
        bail!("no longer an HLS stream");
    };
    match plan_hls(client, &playlist_url, &spec.quality).await? {
        HlsPlan::Proxy(url) => Ok(url),
        HlsPlan::Direct { .. } => bail!("no longer a live stream"),
    }
}

struct Segment {
    seq: u64,
    /// Number in the current upstream session, if it came from that one
    upstream: Option<u64>,
    discontinuity: bool,
    extinf: String,
    url: String,
}

/// The playlist the TV sees. Its numbering only ever goes up, even though every new upstream
/// session starts counting again from 0.
#[derive(Default)]
struct Timeline {
    segments: VecDeque<Segment>,
    /// Discontinuities that have scrolled out of the window
    discontinuity_seq: u64,
    /// Newest upstream number taken from the current session
    upstream_seq: Option<u64>,
    /// Next upstream prefetch segment, downloaded before it is listed
    upcoming: Option<String>,
}

impl Timeline {
    fn start_session(&mut self) {
        self.upstream_seq = None;
        for segment in &mut self.segments {
            segment.upstream = None;
        }
    }

    /// Take over new segments from an upstream playlist. Returns whether there were any.
    fn update(&mut self, raw: &str, base: &Url, window: usize, promote_prefetch: bool) -> bool {
        let mut seq: u64 = 0;
        let mut discontinuity = false;
        let mut extinf: Option<&str> = None;
        let mut listed: Vec<Segment> = Vec::new();
        let mut prefetches: Vec<String> = Vec::new();
        for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                seq = v.trim().parse().unwrap_or(0);
            } else if line == "#EXT-X-DISCONTINUITY" {
                discontinuity = true;
            } else if line.starts_with("#EXTINF:") {
                extinf = Some(line);
            } else if let Some(p) = line.strip_prefix("#EXT-X-TWITCH-PREFETCH:") {
                prefetches.extend(base.join(p.trim()).map(String::from));
            } else if !line.starts_with('#') {
                if let (Some(extinf), Ok(url)) = (extinf.take(), base.join(line)) {
                    listed.push(Segment {
                        seq,
                        upstream: Some(seq),
                        discontinuity: std::mem::take(&mut discontinuity),
                        extinf: extinf.to_string(),
                        url: url.into(),
                    });
                }
                seq += 1;
            }
        }
        // A reconnect can land in the session we were already in: carry on where we left off.
        if let (None, Some(newest)) = (self.upstream_seq, self.segments.back()) {
            self.upstream_seq = listed.iter().find(|s| s.url == newest.url).map(|s| s.seq);
        }
        // Joining a session: start near the live edge, not at the oldest segment on offer.
        if self.upstream_seq.is_none() {
            listed.drain(..listed.len().saturating_sub(window));
        }
        let mut prefetches = prefetches.into_iter();
        self.upcoming = None;
        if promote_prefetch {
            if let Some(url) = prefetches.next() {
                listed.push(Segment {
                    seq,
                    upstream: Some(seq),
                    discontinuity,
                    extinf: "#EXTINF:2.000,live".to_string(),
                    url,
                });
            }
            self.upcoming = prefetches.next();
        }

        let mut added = false;
        for mut segment in listed {
            let upstream = segment.seq;
            if self.upstream_seq.is_some_and(|last| upstream <= last) {
                // A prefetched segment's length was a guess until now.
                let known = self
                    .segments
                    .iter_mut()
                    .find(|s| s.upstream == Some(upstream));
                if let Some(known) = known {
                    known.extinf = segment.extinf;
                }
                continue;
            }
            if let Some(newest) = self.segments.back() {
                segment.seq = newest.seq + 1;
                // A new session, or segments we were too slow to see
                segment.discontinuity |= self.upstream_seq.is_none_or(|last| upstream > last + 1);
            }
            self.upstream_seq = Some(upstream);
            self.segments.push_back(segment);
            added = true;
        }
        while self.segments.len() > window + usize::from(promote_prefetch) {
            if self.segments.pop_front().is_some_and(|s| s.discontinuity) {
                self.discontinuity_seq += 1;
            }
        }
        added
    }

    fn newest_seq(&self) -> Option<u64> {
        let listed = self.segments.back()?.seq;
        Some(listed + u64::from(self.upcoming.is_some()))
    }

    fn downloads(&self) -> Vec<(String, String)> {
        let next_seq = self.segments.back().map_or(0, |s| s.seq + 1);
        self.segments
            .iter()
            .map(|s| (format!("{}.ts", s.seq), s.url.clone()))
            .chain(
                self.upcoming
                    .iter()
                    .map(|url| (format!("{next_seq}.ts"), url.clone())),
            )
            .collect()
    }

    fn render(&self, public_base: &str, target_duration: u64) -> Bytes {
        // Players reject segments longer than the advertised target duration.
        let longest = self
            .segments
            .iter()
            .filter_map(|s| s.extinf["#EXTINF:".len()..].split(',').next()?.parse().ok())
            .fold(0.0, f64::max)
            .round() as u64;
        let mut out = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:{}\n#EXT-X-DISCONTINUITY-SEQUENCE:{}\n",
            target_duration.max(longest),
            self.segments.front().map_or(0, |s| s.seq),
            self.discontinuity_seq,
        );
        for s in &self.segments {
            if s.discontinuity {
                out.push_str("#EXT-X-DISCONTINUITY\n");
            }
            out.push_str(&format!("{}\n{public_base}/seg/{}.ts\n", s.extinf, s.seq));
        }
        Bytes::from(out)
    }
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

/// Whether `/live.mp4` can work: it needs ffmpeg to repackage the stream.
pub async fn can_stream() -> bool {
    let check = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    check.is_ok_and(|s| s.success())
}

/// The stream as one endless MP4, passed on while Twitch is still encoding it. Playlists make
/// the TV wait for whole segments, several of them.
async fn handle_live_mp4(State(state): State<Arc<ProxyState>>) -> Response {
    // Copies the video as is. The delta threshold closes the jump in timestamps after an ad.
    let args = "-v error -fflags nobuffer -probesize 200000 -analyzeduration 500000 \
        -dts_delta_threshold 1 -f mpegts -i pipe:0 -map 0:v:0 -map 0:a:0? -c copy \
        -bsf:a aac_adtstoasc -f mp4 -movflags empty_moov+default_base_moof+frag_keyframe \
        -frag_duration 100000 -flush_packets 1 pipe:1";
    let ffmpeg = Command::new("ffmpeg")
        .args(args.split_whitespace())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let Ok(mut ffmpeg) = ffmpeg else {
        return (StatusCode::NOT_IMPLEMENTED, "ffmpeg is missing").into_response();
    };
    let (Some(input), Some(output)) = (ffmpeg.stdin.take(), ffmpeg.stdout.take()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut feeder = JoinSet::new();
    feeder.spawn(feed_live(state, input));

    // Everything lives in the stream, so ffmpeg and the feeder end when the TV hangs up.
    let body = futures_util::stream::unfold(
        (output, ffmpeg, feeder),
        |(mut output, ffmpeg, feeder)| async move {
            let mut chunk = bytes::BytesMut::with_capacity(64 * 1024);
            match output.read_buf(&mut chunk).await {
                Ok(0) => None,
                read => Some((read.map(|_| chunk.freeze()), (output, ffmpeg, feeder))),
            }
        },
    );
    (
        [
            (header::CONTENT_TYPE, "video/mp4"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(body),
    )
        .into_response()
}

/// Write segments to `out` as their bytes arrive, starting with the newest. A download that
/// breaks off is a short glitch: waiting to know it's whole would cost a segment of delay.
async fn feed_live(state: Arc<ProxyState>, mut out: ChildStdin) {
    let mut seq = state.newest_seq.load(Ordering::Acquire);
    loop {
        // Too far behind to be live: drop what was missed.
        let newest = state.newest_seq.load(Ordering::Acquire);
        if newest >= seq + 2 {
            seq = newest;
        }
        let segment = state
            .segments
            .read()
            .await
            .get(&format!("{seq}.ts"))
            .cloned();
        let Some(segment) = segment else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        state.seg_hits.fetch_add(1, Ordering::Relaxed);
        let mut sent = 0;
        loop {
            // Read before the chunks, so the last ones can't slip in between.
            let done = segment.done.load(Ordering::Acquire);
            let chunks = segment.chunks.read().await[sent..].to_vec();
            sent += chunks.len();
            for chunk in chunks {
                if out.write_all(&chunk).await.is_err() {
                    return;
                }
            }
            if done {
                break;
            }
            let _ =
                tokio::time::timeout(Duration::from_millis(50), segment.notify.notified()).await;
        }
        seq += 1;
    }
}

async fn handle_segment(State(state): State<Arc<ProxyState>>, Path(key): Path<String>) -> Response {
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

    fn upstream() -> Url {
        Url::parse("https://cdn/live/index.m3u8").unwrap()
    }

    fn render(timeline: &Timeline, target_duration: u64) -> String {
        String::from_utf8(timeline.render("http://lan", target_duration).to_vec()).unwrap()
    }

    #[test]
    fn promotes_prefetch() {
        let mut timeline = Timeline::default();
        assert!(timeline.update(RAW, &upstream(), 2, true));
        let text = render(&timeline, 1);
        assert!(text.contains("#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:102\n"));
        let keys: Vec<_> = timeline.downloads().into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["102.ts", "103.ts", "104.ts"]);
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
        let mut timeline = Timeline::default();
        timeline.update(RAW, &upstream(), window, prefetch);
        assert!(render(&timeline, target_duration).contains("#EXT-X-MEDIA-SEQUENCE:101\n"));
        let keys: Vec<_> = timeline.downloads().into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["101.ts", "102.ts", "103.ts"]);
    }

    #[test]
    fn numbering_continues_across_upstream_sessions() {
        let mut timeline = Timeline::default();
        timeline.update(RAW, &upstream(), 3, false);
        assert!(!timeline.update(RAW, &upstream(), 3, false));

        // Reconnecting to the same session adds nothing.
        timeline.start_session();
        assert!(!timeline.update(RAW, &upstream(), 3, false));

        // New sessions count from 0, and may use relative URLs.
        timeline.start_session();
        let restarted = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:0\n#EXTINF:5.005,\nseg/0.ts\n";
        assert!(timeline.update(restarted, &upstream(), 3, false));
        assert_eq!(
            timeline.downloads().last().unwrap(),
            &("104.ts".into(), "https://cdn/live/seg/0.ts".into())
        );
        let text = render(&timeline, 2);
        assert!(text.contains("#EXT-X-TARGETDURATION:5\n#EXT-X-MEDIA-SEQUENCE:102\n"));
        assert!(text.contains("#EXT-X-DISCONTINUITY\n#EXTINF:5.005,\nhttp://lan/seg/104.ts\n"));

        // Once that break scrolls out, the header has to count it.
        let later =
            "#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:2,\n1.ts\n#EXTINF:2,\n2.ts\n#EXTINF:2,\n3.ts\n";
        timeline.update(later, &upstream(), 3, false);
        assert!(render(&timeline, 2).contains("SEQUENCE:105\n#EXT-X-DISCONTINUITY-SEQUENCE:1\n"));
    }

    #[test]
    fn plays_recordings_and_fmp4_directly() {
        let live = "#EXTM3U\n#EXTINF:5.005,\nseg/9.ts\n";
        assert!(matches!(
            plan_media_playlist(upstream(), live),
            HlsPlan::Proxy(_)
        ));
        for (extra, is_live) in [
            ("#EXT-X-ENDLIST", false),
            ("#EXT-X-MAP:URI=\"i.mp4\"", true),
        ] {
            assert_eq!(
                plan_media_playlist(upstream(), &format!("{live}{extra}")),
                HlsPlan::Direct { is_live }
            );
        }
    }
}
