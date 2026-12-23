//! `0cast serve`: a control API on this machine that the 0cast site drives from the browser.

use crate::{
    cast::{self, DiscoveredDevice},
    session::{self, Command, CommandSender, PlayOptions, Status},
};
use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};
use tower_http::cors::CorsLayer;
use tracing::{info, warn};

pub struct Config {
    pub port: u16,
    pub media_bind: SocketAddr,
    pub allowed_origins: Vec<String>,
}

struct Agent {
    media_bind: SocketAddr,
    tvs: Mutex<Vec<DiscoveredDevice>>,
    /// Held while one cast replaces another, so two requests can't both start one
    current: tokio::sync::Mutex<Option<Running>>,
    status: Mutex<Option<watch::Receiver<Status>>>,
    error: Mutex<Option<String>>,
}

struct Running {
    tv: IpAddr,
    commands: CommandSender,
    task: JoinHandle<()>,
}

pub async fn run(cfg: Config) -> anyhow::Result<()> {
    let origins = cfg
        .allowed_origins
        .iter()
        .map(|o| o.trim_end_matches('/').parse())
        .collect::<Result<Vec<HeaderValue>, _>>()?;
    let agent = Arc::new(Agent {
        media_bind: cfg.media_bind,
        tvs: Mutex::default(),
        current: Default::default(),
        status: Mutex::default(),
        error: Mutex::default(),
    });

    let cors = CorsLayer::new()
        .allow_origin(origins.clone())
        .allow_methods([Method::GET, Method::POST])
        .allow_headers([header::CONTENT_TYPE])
        .allow_private_network(true);
    let app = Router::new()
        .route("/api/state", get(state))
        .route("/api/scan", post(scan))
        .route("/api/play", post(play))
        .route("/api/control", post(control))
        .layer(cors)
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let allowed = is_allowed(&req, cfg.port, &origins);
            async move {
                if allowed {
                    next.run(req).await
                } else {
                    StatusCode::FORBIDDEN.into_response()
                }
            }
        }))
        .with_state(agent.clone());

    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, cfg.port)).await?;
    info!("Ready. Open {} to cast", cfg.allowed_origins[0]);
    tokio::spawn({
        let agent = agent.clone();
        async move { refresh_tvs(&agent).await }
    });
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    end_current(&mut *agent.current.lock().await, Command::Stop).await;
    Ok(())
}

/// Only the 0cast site may drive the TV. Checking Host too stops other sites from reaching
/// this port through a domain that resolves to 127.0.0.1.
fn is_allowed(req: &Request, port: u16, origins: &[HeaderValue]) -> bool {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok());
    let local = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    host.is_some_and(|h| local.iter().any(|l| l == h))
        && req
            .headers()
            .get(header::ORIGIN)
            .is_none_or(|o| origins.contains(o))
}

fn fail(status: StatusCode, error: impl std::fmt::Display) -> Response {
    (status, Json(json!({ "error": error.to_string() }))).into_response()
}

async fn state(State(agent): State<Arc<Agent>>) -> Json<Value> {
    let status = agent
        .status
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.borrow().clone());
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "tvs": *agent.tvs.lock().unwrap(),
        "session": status,
        "error": *agent.error.lock().unwrap(),
    }))
}

async fn refresh_tvs(agent: &Agent) {
    match cast::scan(None).await {
        Ok(tvs) => *agent.tvs.lock().unwrap() = tvs,
        Err(e) => warn!("TV scan failed: {e:#}"),
    }
}

async fn scan(State(agent): State<Arc<Agent>>) -> Json<Value> {
    refresh_tvs(&agent).await;
    state(State(agent)).await
}

#[derive(Deserialize)]
struct PlayRequest {
    source: String,
    tv: IpAddr,
    quality: Option<String>,
    #[serde(default)]
    low_latency: bool,
}

async fn play(State(agent): State<Arc<Agent>>, Json(req): Json<PlayRequest>) -> Response {
    if req.source.trim().is_empty() {
        return fail(StatusCode::BAD_REQUEST, "Paste a link first");
    }
    let mut current = agent.current.lock().await;
    let same_tv = current.as_ref().is_some_and(|r| r.tv == req.tv);
    let ending = if same_tv {
        Command::Release
    } else {
        Command::Stop
    };
    end_current(&mut current, ending).await;

    let (status_tx, status_rx) = watch::channel(Status {
        source: req.source.clone(),
        title: req.source.clone(),
        tv: req.tv.to_string(),
        state: "STARTING".into(),
        ..Default::default()
    });
    *agent.error.lock().unwrap() = None;
    *agent.status.lock().unwrap() = Some(status_rx);

    let opts = PlayOptions {
        source: req.source,
        tv: req.tv,
        quality: req.quality.unwrap_or_else(|| "best".into()),
        bind: agent.media_bind,
        low_latency: req.low_latency,
        ..PlayOptions::new(req.tv)
    };
    let (commands, rx) = mpsc::channel(8);
    let task = tokio::spawn({
        let agent = agent.clone();
        async move {
            let result = session::run(opts, status_tx, rx).await;
            if let Err(e) = result {
                warn!("Cast ended: {e:#}");
                *agent.error.lock().unwrap() = Some(format!("{e:#}"));
            }
            *agent.status.lock().unwrap() = None;
        }
    });
    *current = Some(Running {
        tv: req.tv,
        commands,
        task,
    });
    StatusCode::ACCEPTED.into_response()
}

async fn control(State(agent): State<Arc<Agent>>, Json(command): Json<Command>) -> Response {
    let commands = match &*agent.current.lock().await {
        Some(running) if !running.task.is_finished() => running.commands.clone(),
        _ => return fail(StatusCode::CONFLICT, "Nothing is casting"),
    };
    match send(&commands, command).await {
        Ok(()) => state(State(agent)).await.into_response(),
        Err(e) => fail(StatusCode::BAD_GATEWAY, format!("{e:#}")),
    }
}

async fn send(commands: &CommandSender, command: Command) -> anyhow::Result<()> {
    let (tx, rx) = oneshot::channel();
    commands.send((command, tx)).await?;
    rx.await?
}

/// End the running cast and wait until its port is free again.
async fn end_current(current: &mut Option<Running>, command: Command) {
    let Some(Running {
        commands, mut task, ..
    }) = current.take()
    else {
        return;
    };
    let ended = async {
        let _ = send(&commands, command).await;
        let _ = (&mut task).await;
    };
    if tokio::time::timeout(Duration::from_secs(10), ended)
        .await
        .is_err()
    {
        task.abort();
        let _ = task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_site_reaches_the_agent() {
        let site = [HeaderValue::from_static("https://0cast.lakebed.app")];
        let allowed = |host: &str, origin: Option<&str>| {
            let mut req = Request::builder().header(header::HOST, host);
            if let Some(origin) = origin {
                req = req.header(header::ORIGIN, origin);
            }
            is_allowed(&req.body(Default::default()).unwrap(), 8786, &site)
        };
        assert!(allowed("127.0.0.1:8786", Some("https://0cast.lakebed.app")));
        assert!(allowed("127.0.0.1:8786", None));
        assert!(!allowed("127.0.0.1:8786", Some("https://evil.example")));
        assert!(!allowed("127.0.0.1:8786", Some("null")));
        assert!(!allowed("rebind.example:8786", None));
    }
}
