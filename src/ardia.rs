//! The Ardia browser's tabs, through its `ardia` command.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{process::Command, time::timeout};

/// A tab with something playing or paused in it.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MediaTab {
    #[serde(rename(deserialize = "tab"))]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    pub state: String,
    #[serde(default)]
    pub position: Option<f64>,
    #[serde(default)]
    pub duration: Option<f64>,
}

async fn call(method: &str, params: Value) -> Result<Value> {
    let run = Command::new("ardia")
        .args(["call", method, "--json", "--params"])
        .arg(params.to_string())
        .kill_on_drop(true)
        .output();
    let out = timeout(Duration::from_secs(5), run)
        .await
        .context("Ardia isn't answering")?
        .context("Could not run ardia")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

pub async fn media_tabs() -> Result<Vec<MediaTab>> {
    Ok(serde_json::from_value(
        call("media.list", json!({})).await?,
    )?)
}

pub async fn media_tab(tab: &str) -> Result<Option<MediaTab>> {
    Ok(media_tabs().await?.into_iter().find(|t| t.id == tab))
}

pub async fn tab_url(tab: &str) -> Result<String> {
    let tab = call("tabs.get", json!({ "tab": tab })).await?;
    Ok(tab["url"].as_str().unwrap_or_default().to_string())
}

async fn control(params: Value) -> Result<()> {
    call("media.control", params).await?;
    Ok(())
}

pub async fn pause(tab: &str) -> Result<()> {
    control(json!({ "tab": tab, "action": "pause" })).await
}

/// Let the tab's own video end, so the site moves on the way it always does: the playlist's
/// next, autoplay, or nothing if autoplay is off.
pub async fn play_out(tab: &str) -> Result<()> {
    let media = media_tab(tab).await?;
    let Some(duration) = media.and_then(|m| m.duration) else {
        return Ok(());
    };
    // Playing from the very end would start it over.
    let near_end = (duration - 1.0).max(0.0);
    control(json!({ "tab": tab, "action": "seekTo", "seconds": near_end })).await?;
    control(json!({ "tab": tab, "action": "play" })).await
}
