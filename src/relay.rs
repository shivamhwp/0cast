//! Passes a YouTube stream through this machine. Its HD video only comes as HLS that TVs refuse
//! to load themselves, because YouTube doesn't allow other sites' players (CORS).

use crate::{
    proxy::{spawn_http_server, Server},
    source::pick_variant,
};
use anyhow::Result;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use reqwest::Client;
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tracing::debug;
use url::Url;

struct Relay {
    client: Client,
    public_base: String,
    quality: String,
    /// Only links found in the stream's own playlists can be fetched through here
    links: Mutex<HashMap<String, Url>>,
}

/// Returns the server and the address the TV should play.
pub async fn start(
    client: Client,
    playlist: Url,
    quality: String,
    bind_addr: SocketAddr,
    public_base: String,
) -> Result<(Server, String)> {
    let relay = Arc::new(Relay {
        client,
        public_base,
        quality,
        links: Mutex::default(),
    });
    let url = relay.link(playlist);
    let app = Router::new()
        .route("/relay/{key}", get(handle))
        .with_state(relay);
    let tasks = spawn_http_server(bind_addr, app).await?;
    Ok((Server { state: None, tasks }, url))
}

impl Relay {
    fn link(&self, url: Url) -> String {
        let mut hasher = DefaultHasher::new();
        url.hash(&mut hasher);
        let key = format!("{:016x}", hasher.finish());
        let link = format!("{}/relay/{key}", self.public_base);
        self.links.lock().unwrap().insert(key, url);
        link
    }

    fn rewrite(&self, body: &str, base: &Url) -> String {
        let local = |link: &str| base.join(link).map(|u| self.link(u)).unwrap_or_default();
        let mut out = String::with_capacity(body.len());
        for line in body.lines() {
            if let Some((before, rest)) = line.split_once("URI=\"") {
                let (link, after) = rest.split_once('"').unwrap_or((rest, ""));
                out += &format!("{before}URI=\"{}\"{after}", local(link));
            } else if line.starts_with('#') || line.trim().is_empty() {
                out += line;
            } else {
                out += &local(line.trim());
            }
            out.push('\n');
        }
        out
    }
}

/// Keep one variant: the wanted quality in H.264, which every Chromecast plays.
fn narrow(master: &str, quality: &str) -> Option<String> {
    let lines: Vec<&str> = master.lines().collect();
    let h264 = lines
        .windows(2)
        .filter(|l| l[0].starts_with("#EXT-X-STREAM-INF") && l[0].contains("avc1"))
        .flatten()
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let url = pick_variant(&h264, quality)?;
    let at = lines.iter().position(|l| *l == url)?;
    let kept = lines.iter().enumerate().filter(|(i, l)| {
        let variant = l.starts_with("#EXT-X-STREAM-INF") || !l.starts_with('#');
        !variant || *i == at || *i + 1 == at
    });
    Some(kept.map(|(_, l)| *l).collect::<Vec<_>>().join("\n"))
}

async fn handle(
    State(relay): State<Arc<Relay>>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(url) = relay.links.lock().unwrap().get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut req = relay.client.get(url);
    if let Some(range) = headers.get(header::RANGE) {
        req = req.header(header::RANGE, range);
    }
    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(e) => {
            debug!("Relay fetch failed: {e}");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };

    let is_playlist = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|t| t.to_str().ok())
        .is_some_and(|t| t.contains("mpegurl"));
    if is_playlist && resp.status().is_success() {
        let base = resp.url().clone();
        let Ok(body) = resp.text().await else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let body = narrow(&body, &relay.quality).unwrap_or(body);
        return (
            [(header::CONTENT_TYPE, "application/x-mpegurl")],
            relay.rewrite(&body, &base),
        )
            .into_response();
    }

    let mut out = Response::builder().status(resp.status());
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
    ] {
        if let Some(value) = resp.headers().get(&name) {
            out = out.header(name, value);
        }
    }
    out.body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}
