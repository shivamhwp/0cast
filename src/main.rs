mod cast;
mod proxy;
mod source;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::{net::SocketAddr, sync::atomic::Ordering, time::Duration};
use tracing::{error, info, warn};

#[derive(Parser)]
#[command(name = "0cast", version, about = "Low-latency Rust Chromecast streamer")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Scan a LAN subnet for Google Cast / Android TV devices
    Scan {
        /// Subnet prefix, e.g. 192.168.0
        #[arg(long, default_value = "192.168.0")]
        subnet: String,
    },
    /// Cast a Twitch channel, HLS/MP4 URL, or local video file to a TV
    Play {
        /// Source: Twitch channel/URL, .m3u8/.mp4 URL, YouTube URL, or local file path
        source: String,
        /// Target TV IP address
        #[arg(long)]
        tv: String,
        /// Target TV Cast port
        #[arg(long, default_value_t = 8009)]
        port: u16,
        /// Quality selector (best, 1080p, 720p, worst)
        #[arg(long, default_value = "best")]
        quality: String,
        /// Local bind address for the chunked LL-HLS proxy (e.g. 192.168.0.15:8787)
        #[arg(long, default_value = "0.0.0.0:8787")]
        bind: SocketAddr,
        /// Public base URL reachable by the TV (defaults to http://<bind>)
        #[arg(long)]
        public_base: Option<String>,
        /// Number of completed segments to keep in the proxied HLS playlist window
        #[arg(long, default_value_t = 3)]
        window: usize,
        /// EXT-X-TARGETDURATION (seconds) advertised to the Chromecast player
        #[arg(long, default_value_t = 2)]
        target_duration: u64,
        /// Promote Twitch #EXT-X-TWITCH-PREFETCH entries to regular segments (experimental; served only once fully downloaded)
        #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
        prefetch: bool,
        /// Bypass local proxy and cast the upstream URL directly to the TV
        #[arg(long, default_value_t = false)]
        direct: bool,
        /// Keep monitoring playback and auto-recast until the stream ends
        #[arg(long, default_value_t = false)]
        keep: bool,
    },
    /// Show current Cast receiver and media status
    Status {
        #[arg(long)]
        tv: String,
        #[arg(long, default_value_t = 8009)]
        port: u16,
    },
    /// Set TV Cast volume (0.0 to 1.0)
    Volume {
        level: f64,
        #[arg(long)]
        tv: String,
        #[arg(long, default_value_t = 8009)]
        port: u16,
    },
    /// Stop the active Cast app on the TV
    Stop {
        #[arg(long)]
        tv: String,
        #[arg(long, default_value_t = 8009)]
        port: u16,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "zerocast=info,0cast=info".into()),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Scan { subnet } => {
            let devs = cast::scan_subnet(&subnet).await?;
            if devs.is_empty() {
                println!("No Cast devices found on {subnet}.0/24");
            } else {
                for d in devs {
                    println!("{}  {}  ({})", d.ip, d.name, d.model);
                }
            }
        }
        Commands::Status { tv, port } => {
            let mut cc = cast::CastClient::connect(&tv, port).await?;
            let st = cc.get_receiver_status().await?;
            println!(
                "TV {tv}: app={:?} ({:?}) vol={:?} muted={:?}",
                st.display_name, st.app_id, st.volume_level, st.muted
            );
            if let Some(tid) = st.transport_id {
                if let Some(ms) = cc.get_media_status(&tid).await? {
                    println!(
                        "Media: state={} title={:?} t={:.1}s idle={:?}",
                        ms.player_state, ms.title, ms.current_time, ms.idle_reason
                    );
                }
            }
        }
        Commands::Volume { level, tv, port } => {
            let mut cc = cast::CastClient::connect(&tv, port).await?;
            cc.set_volume(level).await?;
            println!("Set volume on {tv} to {:.0}%", level.clamp(0.0, 1.0) * 100.0);
        }
        Commands::Stop { tv, port } => {
            let mut cc = cast::CastClient::connect(&tv, port).await?;
            let st = cc.get_receiver_status().await?;
            if let Some(sid) = st.session_id {
                cc.stop_app(&sid).await?;
                println!("Stopped {:?} on {tv}", st.display_name);
            } else {
                println!("Nothing casting on {tv}");
            }
        }
        Commands::Play {
            source,
            tv,
            port,
            quality,
            bind,
            public_base,
            window,
            target_duration,
            prefetch,
            direct,
            keep,
        } => {
            run_play(
                source,
                tv,
                port,
                quality,
                bind,
                public_base,
                window,
                target_duration,
                prefetch,
                direct,
                keep,
            )
            .await?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_play(
    source_raw: String,
    tv: String,
    port: u16,
    quality: String,
    bind: SocketAddr,
    public_base: Option<String>,
    window: usize,
    target_duration: u64,
    prefetch: bool,
    direct: bool,
    keep: bool,
) -> Result<()> {
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(16)
        .tcp_nodelay(true)
        .user_agent("Mozilla/5.0")
        .build()?;

    let spec = source::SourceSpec::new(source_raw, quality);
    let resolved = spec.resolve(&client).await.context("Failed to resolve source")?;

    let pub_base = public_base.unwrap_or_else(|| format!("http://{bind}"));
    let pub_base = pub_base.trim_end_matches('/').to_string();

    let (cast_url, content_type, title, is_live, proxy_state) = match resolved {
        source::ResolvedSource::Hls {
            playlist_url,
            title,
            is_live,
        } => {
            if direct {
                info!("Casting directly from upstream: {title}");
                (
                    playlist_url,
                    "application/x-mpegurl".to_string(),
                    title,
                    is_live,
                    None,
                )
            } else {
                let state = proxy::start_hls_proxy(
                    client.clone(),
                    spec.clone(),
                    playlist_url,
                    proxy::ProxyConfig {
                        bind_addr: bind,
                        public_base: pub_base.clone(),
                        window,
                        target_duration,
                        promote_prefetch: prefetch,
                    },
                )
                .await?;
                let ll_title = format!("{title} (0cast)");
                (
                    format!("{pub_base}/live.m3u8"),
                    "application/x-mpegurl".to_string(),
                    ll_title,
                    is_live,
                    Some(state),
                )
            }
        }
        source::ResolvedSource::DirectMedia {
            url,
            content_type,
            title,
        } => (url, content_type, title, false, None),
        source::ResolvedSource::LocalFile {
            path,
            content_type,
            title,
        } => {
            let state = proxy::start_file_server(
                client.clone(),
                path,
                content_type.clone(),
                bind,
                pub_base.clone(),
            )
            .await?;
            (
                format!("{pub_base}/file"),
                content_type,
                title,
                false,
                Some(state),
            )
        }
    };

    let mut cc = cast::CastClient::connect(&tv, port).await?;
    let tid = cast::ensure_media_receiver(&mut cc).await?;
    let ms = cc
        .load_media(&tid, &cast_url, &content_type, &title, is_live)
        .await?;
    info!(
        "Casting on {tv} -> title={:?} state={} t={:.1}s url={}",
        ms.title, ms.player_state, ms.current_time, cast_url
    );

    if !keep && proxy_state.is_none() {
        return Ok(());
    }

    // Keep-alive + auto-recovery loop until stream ends or Ctrl+C
    // Chromecast closes idle TLS sockets after ~10s without heartbeat PING/PONG,
    // so we tick every 4s to keep the Cast v2 socket alive and run full checks every 16s.
    let mut offline_streak: u32 = 0;
    let mut last_time: Option<f64> = None;
    let mut stalled_streak: u32 = 0;
    let mut tick: u64 = 0;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("Ctrl+C received, exiting cleanly");
                break;
            }
            _ = tokio::time::sleep(Duration::from_secs(4)) => {}
        }
        tick += 1;

        if let Err(e) = cc.ping().await {
            warn!("Cast heartbeat ping failed ({e:#}); reconnecting");
            if let Ok(new_cc) = cast::CastClient::connect(&tv, port).await {
                cc = new_cc;
            }
            continue;
        }
        // Drain any pending PONG/PING frames without blocking
        let _ = cc.drain_briefly().await;

        if tick % 4 != 0 {
            continue;
        }

        if let Some(ref ps) = proxy_state {
            if is_live && !ps.is_live_recent(30) {
                offline_streak += 1;
                info!("Stream appears offline ({offline_streak}/4)");
                if offline_streak >= 4 {
                    info!("Stream confirmed ended; stopping cast");
                    if let Ok(st) = cc.get_receiver_status().await {
                        if let Some(sid) = st.session_id {
                            let _ = cc.stop_app(&sid).await;
                        }
                    }
                    break;
                }
                continue;
            }
            offline_streak = 0;
        }

        if !keep {
            continue;
        }

        let check = async {
            let _ = cc.ping().await;
            let st = cc.get_receiver_status().await?;
            if st.app_id.as_deref() == Some(cast::APP_DEFAULT_MEDIA_RECEIVER) {
                if let Some(tid) = st.transport_id {
                    if let Some(ms) = cc.get_media_status(&tid).await? {
                        if ms.player_state == "PLAYING" || ms.player_state == "BUFFERING" {
                            if last_time == Some(ms.current_time) && ms.player_state == "PLAYING" {
                                stalled_streak += 1;
                            } else {
                                stalled_streak = 0;
                            }
                            last_time = Some(ms.current_time);
                            if stalled_streak < 4 {
                                if let Some(ref ps) = proxy_state {
                                    info!(
                                        "OK: state={} t={:.1}s m3u8={} segs={}",
                                        ms.player_state,
                                        ms.current_time,
                                        ps.m3u8_hits.load(Ordering::Relaxed),
                                        ps.seg_hits.load(Ordering::Relaxed),
                                    );
                                } else {
                                    info!("OK: state={} t={:.1}s", ms.player_state, ms.current_time);
                                }
                                return Ok::<(), anyhow::Error>(());
                            }
                            warn!("Playback stalled at t={:.1}s; recasting", ms.current_time);
                        }
                    }
                }
            }
            warn!("Cast not active on {tv}; recasting {title}");
            let tid = cast::ensure_media_receiver(&mut cc).await?;
            let reload_url = if direct {
                match spec.resolve(&client).await? {
                    source::ResolvedSource::Hls { playlist_url, .. } => playlist_url,
                    _ => cast_url.clone(),
                }
            } else {
                cast_url.clone()
            };
            cc.load_media(&tid, &reload_url, &content_type, &title, is_live)
                .await?;
            stalled_streak = 0;
            last_time = None;
            Ok(())
        }
        .await;

        if let Err(e) = check {
            error!("Cast heartbeat/check error: {e:#} — reconnecting");
            match cast::CastClient::connect(&tv, port).await {
                Ok(new_cc) => cc = new_cc,
                Err(ce) => warn!("Reconnect failed: {ce:#}"),
            }
        }
    }

    Ok(())
}
