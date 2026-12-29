mod ardia;
mod cast;
mod proxy;
mod relay;
mod serve;
mod session;
mod source;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use session::{Command, PlayOptions, Status};
use std::net::{IpAddr, SocketAddr};
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Parser)]
#[command(
    name = "0cast",
    version,
    about = "Low-latency Rust Chromecast streamer"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Args)]
struct Tv {
    /// TV IP address or part of its name [default: the only TV on this network]
    #[arg(long)]
    tv: Option<String>,
    /// TV Cast port
    #[arg(long, default_value_t = 8009)]
    port: u16,
}

impl Tv {
    async fn connect(&self) -> Result<(IpAddr, cast::CastClient)> {
        let ip = cast::find_tv(self.tv.as_deref()).await?;
        Ok((ip, cast::CastClient::connect(ip, self.port).await?))
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Let https://0cast.lakebed.app cast from this machine
    Serve {
        /// Local port the site talks to
        #[arg(long, default_value_t = 8786)]
        port: u16,
        /// Address the TV loads video from
        #[arg(long, default_value_t = session::DEFAULT_MEDIA_BIND)]
        bind: SocketAddr,
        /// Sites allowed to control this machine
        #[arg(long, default_value = "https://0cast.lakebed.app")]
        origin: Vec<String>,
    },
    /// Scan the LAN for Google Cast / Android TV devices
    Scan {
        /// Subnet prefix, e.g. 192.168.0 [default: this machine's network]
        #[arg(long)]
        subnet: Option<String>,
    },
    /// Cast a Twitch channel, HLS/MP4 URL, or local video file to a TV
    Play {
        /// Source: Twitch channel/URL, .m3u8/.mp4 URL, YouTube URL, or local file path
        source: String,
        #[command(flatten)]
        tv: Tv,
        /// Quality selector (best, 1080p, 720p, worst)
        #[arg(long, default_value = "best")]
        quality: String,
        /// Address the TV loads video from
        #[arg(long, default_value_t = session::DEFAULT_MEDIA_BIND)]
        bind: SocketAddr,
        /// Public base URL reachable by the TV [default: this machine's LAN address]
        #[arg(long)]
        public_base: Option<String>,
        /// Number of completed segments to keep in the proxied HLS playlist window
        #[arg(long, default_value_t = 3)]
        window: usize,
        /// EXT-X-TARGETDURATION (seconds) advertised to the Chromecast player
        #[arg(long, default_value_t = 2)]
        target_duration: u64,
        /// Promote Twitch #EXT-X-TWITCH-PREFETCH entries to regular segments (experimental)
        #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
        prefetch: bool,
        /// Play as close to live as possible; falls back to a safe buffer if the TV stalls
        #[arg(long, default_value_t = false, conflicts_with_all = ["window", "prefetch", "direct"])]
        low_latency: bool,
        /// Bypass local proxy and cast the upstream URL directly to the TV
        #[arg(long, default_value_t = false)]
        direct: bool,
        /// Keep monitoring playback and auto-recast until the stream ends
        #[arg(long, default_value_t = false)]
        keep: bool,
    },
    /// Show current Cast receiver and media status
    Status {
        #[command(flatten)]
        tv: Tv,
    },
    /// Set TV Cast volume (0.0 to 1.0)
    Volume {
        level: f64,
        #[command(flatten)]
        tv: Tv,
    },
    /// Stop the active Cast app on the TV
    Stop {
        #[command(flatten)]
        tv: Tv,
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
        Commands::Serve { port, bind, origin } => {
            serve::run(serve::Config {
                port,
                media_bind: bind,
                allowed_origins: origin,
            })
            .await?;
        }
        Commands::Scan { subnet } => {
            let devs = cast::scan(subnet.as_deref()).await?;
            if devs.is_empty() {
                println!("No Cast devices found. Is the TV on, and on the same Wi-Fi?");
            }
            for d in devs {
                println!("{}  {}  ({})", d.ip, d.name, d.model);
            }
        }
        Commands::Status { tv } => {
            let (ip, mut cc) = tv.connect().await?;
            let st = cc.get_receiver_status().await?;
            println!(
                "TV {ip}: app={:?} ({:?}) vol={:?} muted={:?}",
                st.display_name, st.app_id, st.volume_level, st.muted
            );
            if st.app_id.as_deref() != Some(cast::APP_DEFAULT_MEDIA_RECEIVER) {
                return Ok(());
            }
            if let Some(tid) = st.transport_id {
                if let Some(ms) = cc.get_media_status(&tid).await? {
                    println!(
                        "Media: state={} title={:?} t={:.1}s idle={:?}",
                        ms.player_state, ms.title, ms.current_time, ms.idle_reason
                    );
                }
            }
        }
        Commands::Volume { level, tv } => {
            let (ip, mut cc) = tv.connect().await?;
            cc.set_volume(Some(level), Some(false)).await?;
            println!(
                "Set volume on {ip} to {:.0}%",
                level.clamp(0.0, 1.0) * 100.0
            );
        }
        Commands::Stop { tv } => {
            let (ip, mut cc) = tv.connect().await?;
            let st = cc.get_receiver_status().await?;
            match st.session_id {
                Some(sid) if !st.idle_screen => {
                    cc.stop_app(&sid).await?;
                    println!("Stopped {:?} on {ip}", st.display_name);
                }
                _ => println!("Nothing casting on {ip}"),
            }
        }
        Commands::Play {
            source,
            tv,
            quality,
            bind,
            public_base,
            window,
            target_duration,
            prefetch,
            low_latency,
            direct,
            keep,
        } => {
            play(PlayOptions {
                source,
                tv: cast::find_tv(tv.tv.as_deref()).await?,
                port: tv.port,
                quality,
                bind,
                public_base,
                window,
                target_duration,
                prefetch,
                low_latency,
                direct,
                keep,
                start: 0.0,
            })
            .await?;
        }
    }

    Ok(())
}

async fn play(opts: PlayOptions) -> Result<()> {
    let (commands, rx) = mpsc::channel(1);
    let (status, _) = watch::channel(Status::default());
    let run = session::run(opts, status, rx);
    tokio::pin!(run);
    tokio::select! {
        result = &mut run => return result.map(|_| ()),
        _ = tokio::signal::ctrl_c() => {}
    }
    // The TV can't keep playing without this process, so close its player too.
    let (reply, _stopped) = oneshot::channel();
    let _ = commands.try_send((Command::Stop, reply));
    tokio::select! {
        result = run => result.map(|_| ()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}
