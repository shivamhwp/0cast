//! One cast, from resolving the source to the end of playback. Shared by `play` and `serve`.

use crate::{
    cast::{self, CastClient, MediaStatus},
    proxy::{self, HlsPlan},
    relay,
    source::{ResolvedSource, SourceSpec},
};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use tracing::{debug, info, warn};

pub const DEFAULT_MEDIA_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8787);

/// Chromecast drops connections that stay silent for about 10 seconds.
const TICK: Duration = Duration::from_secs(4);
const STALL_LIMIT: Duration = Duration::from_secs(60);
/// Close to live there's almost no buffer, so a pause this long means the TV can't keep up.
const LOW_LATENCY_STALL_LIMIT: Duration = Duration::from_secs(8);
const OFFLINE_LIMIT_SECS: u64 = 90;
const UNREACHABLE_LIMIT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct PlayOptions {
    pub source: String,
    pub tv: IpAddr,
    pub port: u16,
    pub quality: String,
    pub bind: SocketAddr,
    pub public_base: Option<String>,
    pub window: usize,
    pub target_duration: u64,
    pub prefetch: bool,
    /// Play as close to live as possible: overrides `window` and `prefetch`
    pub low_latency: bool,
    pub direct: bool,
    /// Recast when playback stalls or drops
    pub keep: bool,
    /// Where to start a recording, in seconds
    pub start: f64,
}

impl PlayOptions {
    pub fn new(tv: IpAddr) -> Self {
        Self {
            source: String::new(),
            tv,
            port: 8009,
            quality: "best".into(),
            bind: DEFAULT_MEDIA_BIND,
            public_base: None,
            window: proxy::SAFE_WINDOW,
            target_duration: 2,
            prefetch: false,
            low_latency: false,
            direct: false,
            keep: true,
            start: 0.0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    pub source: String,
    pub title: String,
    pub tv: String,
    /// "STARTING", then the TV's own player state
    pub state: String,
    pub is_live: bool,
    pub low_latency: bool,
    pub time: f64,
    pub duration: Option<f64>,
    pub volume: Option<f64>,
    pub muted: bool,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(tag = "action", content = "value", rename_all = "lowercase")]
pub enum Command {
    Pause,
    Resume,
    /// Jump by this many seconds
    Seek(f64),
    Volume(f64),
    Mute(bool),
    Stop,
    /// End this session but leave the TV's player open for the next one
    #[serde(skip)]
    Release,
}

pub type CommandSender = mpsc::Sender<(Command, oneshot::Sender<Result<()>>)>;
pub type CommandReceiver = mpsc::Receiver<(Command, oneshot::Sender<Result<()>>)>;

struct Media {
    url: String,
    content_type: String,
    title: String,
    is_live: bool,
    /// Sound comes as separate AAC files, which the TV has to be told
    split_audio: bool,
}

struct Session {
    opts: PlayOptions,
    spec: SourceSpec,
    client: reqwest::Client,
    media: Media,
    server: Option<proxy::Server>,
    cc: CastClient,
    status: watch::Sender<Status>,
    /// Left low latency, but the TV hasn't loaded the playlist yet
    reload_pending: bool,
    /// Last playback position and when it moved
    progress: (f64, Instant),
    last_contact: Instant,
    finished: bool,
}

/// Cast `opts.source` and follow it until it ends, someone stops it, or `commands` says so.
/// Returns whether it played to its end.
pub async fn run(
    opts: PlayOptions,
    status: watch::Sender<Status>,
    mut commands: CommandReceiver,
) -> Result<bool> {
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(16)
        .connect_timeout(Duration::from_secs(10))
        .tcp_nodelay(true)
        .user_agent("Mozilla/5.0")
        .build()?;

    let mut cc = CastClient::connect(opts.tv, opts.port)
        .await
        .with_context(|| format!("TV at {} isn't answering. Is it turned on?", opts.tv))?;
    let spec = SourceSpec::new(opts.source.clone(), opts.quality.clone());

    // Opening the TV's player takes seconds, so look the stream up meanwhile.
    let preparing = async {
        let preparing = prepare(&opts, &spec, &client);
        tokio::pin!(preparing);
        loop {
            tokio::select! {
                prepared = &mut preparing => return prepared.map(Some),
                Some((command, reply)) = commands.recv() => {
                    if matches!(command, Command::Stop | Command::Release) {
                        let _ = reply.send(Ok(()));
                        return Ok(None);
                    }
                    let _ = reply.send(Err(anyhow!("Still starting")));
                }
            }
        }
    };
    let mut opened = None;
    let prepared = {
        let opening = cast::open_player_if_idle(&mut cc);
        tokio::pin!(preparing, opening);
        let mut waiting = true;
        let prepared = loop {
            tokio::select! {
                prepared = &mut preparing => break prepared,
                result = &mut opening, if waiting => {
                    opened = result.unwrap_or(None);
                    waiting = false;
                }
            }
        };
        if waiting {
            // With nothing to play, only wait long enough to close the player again.
            let limit = if matches!(prepared, Ok(Some(_))) {
                30
            } else {
                5
            };
            if let Ok(result) = timeout(Duration::from_secs(limit), opening).await {
                opened = result.unwrap_or(None);
            }
        }
        prepared
    };
    let (media, server) = match prepared {
        Ok(Some(prepared)) => prepared,
        other => {
            // Don't leave the empty player on the TV, or close one that isn't ours.
            if let Some(sid) = opened {
                let _ = timeout(Duration::from_secs(3), async {
                    if cc.get_receiver_status().await?.session_id.as_ref() == Some(&sid) {
                        cc.stop_app(&sid).await?;
                    }
                    anyhow::Ok(())
                })
                .await;
            }
            return other.map(|_| false);
        }
    };
    status.send_modify(|s| {
        s.title = media.title.clone();
        s.is_live = media.is_live;
        s.low_latency = opts.low_latency && server.as_ref().is_some_and(|s| s.state.is_some());
    });

    // The TV may have hung up while a slow link was being resolved.
    if cc.get_receiver_status().await.is_err() {
        cc = CastClient::connect(opts.tv, opts.port).await?;
    }

    let start = opts.start;
    let mut session = Session {
        opts,
        spec,
        client,
        media,
        server,
        cc,
        status,
        reload_pending: false,
        progress: (start, Instant::now()),
        last_contact: Instant::now(),
        finished: false,
    };
    let result = session.follow(&mut commands).await;
    if let Some(server) = session.server.take() {
        server.stop().await;
    }
    result.map(|_| session.finished)
}

/// Resolve the source and start whatever server the TV needs to reach it.
async fn prepare(
    opts: &PlayOptions,
    spec: &SourceSpec,
    client: &reqwest::Client,
) -> Result<(Media, Option<proxy::Server>)> {
    let public_base = match &opts.public_base {
        Some(base) => base.trim_end_matches('/').to_string(),
        None if opts.bind.ip().is_unspecified() => {
            let ip = cast::local_ip_towards(opts.tv)?;
            format!("http://{}", SocketAddr::new(ip, opts.bind.port()))
        }
        None => format!("http://{}", opts.bind),
    };

    let hls = "application/x-mpegurl".to_string();
    Ok(match spec.resolve(client).await? {
        ResolvedSource::Hls {
            playlist_url,
            title,
        } => match proxy::plan_hls(client, &playlist_url, &spec.quality).await? {
            HlsPlan::Proxy(url) if !opts.direct => {
                let cfg = proxy::ProxyConfig {
                    bind_addr: opts.bind,
                    public_base: public_base.clone(),
                    window: if opts.low_latency { 1 } else { opts.window },
                    target_duration: opts.target_duration,
                    promote_prefetch: opts.prefetch || opts.low_latency,
                };
                let server = proxy::start_hls_proxy(client.clone(), spec.clone(), url, cfg).await?;
                let (url, content_type) = if opts.low_latency && proxy::can_stream().await {
                    (format!("{public_base}/live.mp4"), "video/mp4".into())
                } else {
                    (format!("{public_base}/live.m3u8"), hls)
                };
                let media = Media {
                    url,
                    content_type,
                    title,
                    is_live: true,
                    split_audio: false,
                };
                (media, Some(server))
            }
            HlsPlan::Direct { is_live } if !opts.direct && spec.youtube_id().is_some() => {
                let (server, url) = relay::start(
                    client.clone(),
                    playlist_url.parse()?,
                    spec.quality.clone(),
                    opts.bind,
                    public_base,
                )
                .await?;
                let media = Media {
                    url,
                    content_type: hls,
                    title,
                    is_live,
                    split_audio: true,
                };
                (media, Some(server))
            }
            plan => {
                let media = Media {
                    url: playlist_url,
                    content_type: hls,
                    title,
                    is_live: !matches!(plan, HlsPlan::Direct { is_live: false }),
                    split_audio: false,
                };
                (media, None)
            }
        },
        ResolvedSource::DirectMedia {
            url,
            content_type,
            title,
        } => {
            let media = Media {
                url,
                content_type,
                title,
                is_live: false,
                split_audio: false,
            };
            (media, None)
        }
        ResolvedSource::LocalFile {
            path,
            content_type,
            title,
        } => {
            let media = Media {
                url: format!("{public_base}/file"),
                content_type,
                title,
                is_live: false,
                split_audio: false,
            };
            (
                media,
                Some(proxy::start_file_server(path, opts.bind).await?),
            )
        }
    })
}

impl Session {
    /// Start playing, then keep up with the TV and `commands` until it's over.
    async fn follow(&mut self, commands: &mut CommandReceiver) -> Result<()> {
        if let Err(e) = self.load().await {
            if !self.leave_low_latency(&format!("{e:#}")) {
                return Err(e);
            }
            // The connection itself may be what failed.
            self.cc = CastClient::connect(self.opts.tv, self.opts.port).await?;
            self.load().await?;
        }

        if !self.opts.keep && self.server.is_none() {
            return Ok(());
        }

        // The Mac has to stay awake to feed the TV. Ends with this process or self.
        #[cfg(target_os = "macos")]
        let _awake = tokio::process::Command::new("caffeinate")
            .arg("-i")
            .arg("-w")
            .arg(std::process::id().to_string())
            .kill_on_drop(true)
            .spawn();

        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                Some((command, reply)) = commands.recv() => {
                    let done = matches!(command, Command::Stop | Command::Release);
                    let _ = reply.send(self.command(command).await);
                    if done {
                        return Ok(());
                    }
                }
                _ = tick.tick() => {
                    if let Some(reason) = self.check().await? {
                        info!("{reason}");
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn load(&mut self) -> Result<()> {
        let transport = cast::ensure_media_receiver(&mut self.cc).await?;
        let m = &self.media;
        let mut media = json!({
            "contentId": m.url,
            "contentType": m.content_type,
            "streamType": if m.is_live { "LIVE" } else { "BUFFERED" },
            "metadata": { "metadataType": 0, "title": m.title },
        });
        if m.split_audio {
            media["hlsSegmentFormat"] = json!("aac");
            media["hlsVideoSegmentFormat"] = json!("mpeg2_ts");
        }
        let start = if m.is_live { 0.0 } else { self.progress.0 };
        let ms = self.cc.load_media(&transport, &m.url, media, start).await?;
        info!("Casting {} to {} ({})", m.title, self.opts.tv, m.url);
        self.reload_pending = false;
        self.progress = (ms.current_time, Instant::now());
        self.publish(&ms);
        Ok(())
    }

    fn publish(&self, ms: &MediaStatus) {
        self.status.send_modify(|s| {
            s.state = ms.player_state.clone();
            s.time = ms.current_time;
            // Updates after the first can leave the duration out.
            s.duration = ms.duration.or(s.duration);
        });
    }

    /// Switch to the normal playlist if this cast was in low latency. The caller reloads.
    fn leave_low_latency(&mut self, problem: &str) -> bool {
        if !self.status.borrow().low_latency {
            return false;
        }
        warn!("Low latency: {problem}; going back to a safe buffer");
        if let Some(proxy) = self.server.as_ref().and_then(|s| s.state.as_ref()) {
            proxy.use_safe_window();
        }
        self.media.url = self.media.url.replace("/live.mp4", "/live.m3u8");
        self.media.content_type = "application/x-mpegurl".into();
        self.status.send_modify(|s| s.low_latency = false);
        self.reload_pending = true;
        true
    }

    fn is_ours(&self, ms: &MediaStatus) -> bool {
        ms.content_id.as_deref().is_none_or(|c| {
            c == self.media.url
                || (self.reload_pending && c == self.media.url.replace("/live.m3u8", "/live.mp4"))
        })
    }

    /// The transport of the media player and what it's playing, if that is our cast.
    async fn our_media(&mut self) -> Result<Option<(String, MediaStatus)>> {
        let st = self.cc.get_receiver_status().await?;
        let Some(transport) = st.transport_id else {
            return Ok(None);
        };
        if st.app_id.as_deref() != Some(cast::APP_DEFAULT_MEDIA_RECEIVER) {
            return Ok(None);
        }
        let ms = self.cc.get_media_status(&transport).await?;
        Ok(ms.filter(|ms| self.is_ours(ms)).map(|ms| (transport, ms)))
    }

    async fn command(&mut self, command: Command) -> Result<()> {
        let payload = match command {
            Command::Release => return Ok(()),
            Command::Stop => return self.stop_tv().await,
            Command::Volume(level) => {
                self.cc.set_volume(Some(level), None).await?;
                self.status.send_modify(|s| s.volume = Some(level));
                return Ok(());
            }
            Command::Mute(muted) => {
                self.cc.set_volume(None, Some(muted)).await?;
                self.status.send_modify(|s| s.muted = muted);
                return Ok(());
            }
            Command::Pause => json!({"type": "PAUSE"}),
            Command::Resume => json!({"type": "PLAY"}),
            Command::Seek(_) => json!({"type": "SEEK"}),
        };
        let (transport, ms) = self
            .our_media()
            .await?
            .context("Nothing is playing on the TV")?;
        let mut payload = payload;
        payload["mediaSessionId"] = json!(ms.media_session_id);
        if let Command::Seek(delta) = command {
            payload["currentTime"] = json!((ms.current_time + delta).max(0.0));
        }
        if let Some(ms) = self.cc.media_request(&transport, payload).await? {
            self.progress = (ms.current_time, Instant::now());
            self.publish(&ms);
        }
        Ok(())
    }

    /// Close the TV's player, unless it's showing something that isn't ours.
    async fn stop_tv(&mut self) -> Result<()> {
        let st = self.cc.get_receiver_status().await?;
        if st.app_id.as_deref() != Some(cast::APP_DEFAULT_MEDIA_RECEIVER) {
            return Ok(());
        }
        if let (Some(sid), Some(transport)) = (st.session_id, st.transport_id) {
            let playing = self.cc.get_media_status(&transport).await.unwrap_or(None);
            if playing.is_none_or(|ms| self.is_ours(&ms)) {
                self.cc.stop_app(&sid).await?;
            }
        }
        Ok(())
    }

    /// One look at the stream and the TV. Returns why the cast is over, once it is.
    async fn check(&mut self) -> Result<Option<String>> {
        let proxy = self.server.as_ref().and_then(|s| s.state.as_ref());
        if proxy.is_some_and(|p| !p.is_live_recent(OFFLINE_LIMIT_SECS)) {
            let _ = self.stop_tv().await;
            self.finished = true;
            return Ok(Some("The stream ended".into()));
        }

        match self.check_tv().await {
            Ok(over) => {
                self.last_contact = Instant::now();
                Ok(over)
            }
            Err(e) if self.last_contact.elapsed() > UNREACHABLE_LIMIT => {
                Err(e.context("Lost the TV"))
            }
            Err(e) => {
                warn!("TV check failed ({e:#}); reconnecting");
                match CastClient::connect(self.opts.tv, self.opts.port).await {
                    Ok(cc) => self.cc = cc,
                    Err(e) => debug!("Reconnect failed: {e:#}"),
                }
                Ok(None)
            }
        }
    }

    async fn check_tv(&mut self) -> Result<Option<String>> {
        self.cc.ping().await?;
        let st = self.cc.get_receiver_status().await?;
        self.status.send_modify(|s| {
            s.volume = st.volume_level;
            s.muted = st.muted.unwrap_or(false);
        });

        let player_open = st.app_id.as_deref() == Some(cast::APP_DEFAULT_MEDIA_RECEIVER);
        if st.app_id.is_some() && !player_open && !st.idle_screen {
            let app = st.display_name.unwrap_or_else(|| "another app".into());
            return Ok(Some(format!("Someone opened {app} on the TV")));
        }

        let mut problem = "playback stopped";
        if let (true, Some(transport)) = (player_open, st.transport_id) {
            if let Some(ms) = self.cc.get_media_status(&transport).await? {
                if !self.is_ours(&ms) || ms.idle_reason.as_deref() == Some("INTERRUPTED") {
                    return Ok(Some("Someone cast something else".into()));
                }
                self.publish(&ms);
                if self.reload_pending {
                    problem = "playlist not loaded yet";
                } else if ms.is_active() {
                    if ms.current_time != self.progress.0 || ms.player_state == "PAUSED" {
                        self.progress = (ms.current_time, Instant::now());
                    }
                    let limit = if self.status.borrow().low_latency {
                        LOW_LATENCY_STALL_LIMIT
                    } else {
                        STALL_LIMIT
                    };
                    if self.progress.1.elapsed() < limit {
                        self.log_ok(&ms);
                        return Ok(None);
                    }
                    problem = "playback stalled";
                } else {
                    match ms.idle_reason.as_deref() {
                        Some("CANCELLED") => return Ok(Some("Stopped from the TV".into())),
                        Some("FINISHED") if !self.media.is_live => {
                            self.finished = true;
                            return Ok(Some("Finished playing".into()));
                        }
                        _ => {}
                    }
                }
            }
        }

        let reload = self.leave_low_latency(problem) || self.reload_pending;
        if !reload && !self.opts.keep {
            return Ok(Some(format!("Ended: {problem}")));
        }
        warn!("Recasting: {problem}");
        // Links can expire, so look them up again. A live proxy does that by itself.
        if self.server.as_ref().is_none_or(|s| s.state.is_none()) {
            if let Some(server) = self.server.take() {
                server.stop().await;
            }
            (self.media, self.server) = prepare(&self.opts, &self.spec, &self.client).await?;
        }
        self.load().await?;
        Ok(None)
    }

    fn log_ok(&self, ms: &MediaStatus) {
        let (m3u8, segs) = self
            .server
            .as_ref()
            .and_then(|s| s.state.as_ref())
            .map(|p| {
                (
                    p.m3u8_hits.load(Ordering::Relaxed),
                    p.seg_hits.load(Ordering::Relaxed),
                )
            })
            .unwrap_or_default();
        debug!(
            "OK: state={} t={:.1}s m3u8={m3u8} segs={segs}",
            ms.player_state, ms.current_time
        );
    }
}
