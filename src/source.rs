use anyhow::{anyhow, bail, Context, Result};
use reqwest::Client;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use tokio::process::Command;
use tracing::{debug, warn};
use url::Url;

const TWITCH_CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";

#[derive(Debug, Clone)]
pub enum ResolvedSource {
    /// Live or VOD HLS playlist URL (can be proxied through the LL-HLS engine or cast directly)
    Hls { playlist_url: String, title: String },
    /// Direct progressive media URL (MP4, WebM, etc.)
    DirectMedia {
        url: String,
        content_type: String,
        title: String,
    },
    /// Local media file served over HTTP by 0cast
    LocalFile {
        path: PathBuf,
        content_type: String,
        title: String,
    },
}

#[derive(Debug, Clone)]
pub struct SourceSpec {
    pub raw: String,
    pub quality: String,
}

impl SourceSpec {
    pub fn new(raw: impl Into<String>, quality: impl Into<String>) -> Self {
        let mut raw: String = raw.into().trim().to_string();
        // Accept links pasted without a scheme, like `twitch.tv/theo`.
        let host = raw.split('/').next().unwrap_or("");
        if raw.contains('/')
            && host.contains('.')
            && !host.starts_with('.')
            && !raw.contains("://")
            && !Path::new(&raw).exists()
        {
            raw = format!("https://{raw}");
        }
        Self {
            raw,
            quality: quality.into(),
        }
    }

    pub fn twitch_channel(&self) -> Option<String> {
        let s = self.raw.trim();
        if let Some(ch) = s.strip_prefix("twitch:") {
            let ch = ch.trim().trim_matches('/');
            if !ch.is_empty() {
                return Some(ch.to_lowercase());
            }
        }
        if let Ok(u) = Url::parse(s) {
            if let Some(host) = u.host_str() {
                if host == "twitch.tv" || host.ends_with(".twitch.tv") {
                    let seg = u.path().trim_matches('/').split('/').next().unwrap_or("");
                    if !seg.is_empty() && seg != "videos" && seg != "directory" {
                        return Some(seg.to_lowercase());
                    }
                }
            }
        }
        if !s.is_empty()
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !Path::new(s).exists()
        {
            return Some(s.to_lowercase());
        }
        None
    }

    pub fn youtube_id(&self) -> Option<String> {
        youtube_id(&Url::parse(self.raw.trim()).ok()?)
    }

    pub async fn resolve(&self, client: &Client) -> Result<ResolvedSource> {
        let s = self.raw.trim();

        // 1. Local file
        let p = Path::new(s);
        if p.exists() && p.is_file() {
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let content_type = match ext.as_str() {
                "mp4" | "m4v" | "mov" => "video/mp4",
                "webm" => "video/webm",
                "mkv" => "video/x-matroska",
                "ts" => "video/mp2t",

                "mp3" => "audio/mpeg",
                "m4a" | "aac" => "audio/mp4",
                // The site can name any path, and whatever is cast is readable on the LAN.
                _ => bail!("Only video and audio files can be cast"),
            }
            .to_string();
            let title = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Local Video")
                .to_string();
            return Ok(ResolvedSource::LocalFile {
                path: p.to_path_buf(),
                content_type,
                title,
            });
        }

        // 2. Native Rust Twitch GQL + Usher LL-HLS resolver
        if let Some(channel) = self.twitch_channel() {
            match resolve_twitch_native(client, &channel, &self.quality).await {
                Ok(playlist_url) => {
                    return Ok(ResolvedSource::Hls {
                        playlist_url,
                        title: format!("{} - Twitch", capitalize(&channel)),
                    });
                }
                Err(e) => {
                    warn!("Native Twitch resolver failed ({e:#}); trying streamlink fallback");
                    if let Ok(url) = resolve_via_streamlink(
                        &format!("https://www.twitch.tv/{channel}"),
                        &self.quality,
                    )
                    .await
                    {
                        return Ok(ResolvedSource::Hls {
                            playlist_url: url,
                            title: format!("{} - Twitch", capitalize(&channel)),
                        });
                    }
                    return Err(e);
                }
            }
        }

        // 3. Direct HLS / MP4 URL
        if let Ok(u) = Url::parse(s) {
            let path_lower = u.path().to_lowercase();
            if path_lower.ends_with(".m3u8") {
                return Ok(ResolvedSource::Hls {
                    playlist_url: s.to_string(),
                    title: u.host_str().unwrap_or("Live Stream").to_string(),
                });
            }
            if path_lower.ends_with(".mp4") || path_lower.ends_with(".webm") {
                let ct = if path_lower.ends_with(".webm") {
                    "video/webm"
                } else {
                    "video/mp4"
                };
                return Ok(ResolvedSource::DirectMedia {
                    url: s.to_string(),
                    content_type: ct.to_string(),
                    title: u
                        .path_segments()
                        .and_then(|mut it| it.next_back())
                        .unwrap_or("Video")
                        .to_string(),
                });
            }
        }

        // 4. Universal fallback: yt-dlp -> streamlink
        let ytdlp_err = match resolve_via_ytdlp(s).await {
            Ok((playlist_url, title, true)) => {
                return Ok(ResolvedSource::Hls {
                    playlist_url,
                    title,
                });
            }
            Ok((url, title, false)) => {
                return Ok(ResolvedSource::DirectMedia {
                    url,
                    content_type: "video/mp4".to_string(),
                    title,
                });
            }
            Err(e) => e,
        };

        // Streamlink is optional, so yt-dlp's reason is the useful one when both fail.
        let url = resolve_via_streamlink(s, &self.quality)
            .await
            .map_err(|_| ytdlp_err)?;
        Ok(ResolvedSource::Hls {
            playlist_url: url,
            title: s.to_string(),
        })
    }
}

#[derive(Deserialize)]
struct GqlResp {
    data: Option<GqlData>,
}
#[derive(Deserialize)]
struct GqlData {
    #[serde(rename = "streamPlaybackAccessToken")]
    token: Option<PlaybackToken>,
}
#[derive(Deserialize)]
struct PlaybackToken {
    value: String,
    signature: String,
}

async fn resolve_twitch_native(client: &Client, channel: &str, quality: &str) -> Result<String> {
    let gql_body = serde_json::json!({
        "operationName": "PlaybackAccessToken_Template",
        "query": "query PlaybackAccessToken_Template($login: String!, $isLive: Boolean!, $vodID: ID!, $isVod: Boolean!, $playerType: String!) { streamPlaybackAccessToken(channelName: $login, params: {platform: \"web\", playerBackend: \"mediaplayer\", playerType: $playerType}) @include(if: $isLive) { value signature __typename } videoPlaybackAccessToken(id: $vodID, params: {platform: \"web\", playerBackend: \"mediaplayer\", playerType: $playerType}) @include(if: $isVod) { value signature __typename } }",
        "variables": {
            "isLive": true,
            "login": channel,
            "isVod": false,
            "vodID": "",
            "playerType": "site"
        }
    });

    let gql_resp: GqlResp = client
        .post("https://gql.twitch.tv/gql")
        .header("Client-ID", TWITCH_CLIENT_ID)
        .json(&gql_body)
        .send()
        .await
        .context("Twitch GQL request failed")?
        .error_for_status()
        .context("Twitch GQL HTTP error")?
        .json()
        .await
        .context("Failed to decode Twitch GQL JSON")?;

    let token = gql_resp
        .data
        .and_then(|d| d.token)
        .ok_or_else(|| anyhow!("Twitch channel '{channel}' returned no playback token"))?;

    let rand_p: u32 = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos()
        % 9_000_000)
        + 1_000_000;

    let mut usher = Url::parse(&format!(
        "https://usher.ttvnw.net/api/channel/hls/{channel}.m3u8"
    ))?;
    usher
        .query_pairs_mut()
        .append_pair("acmb", "e30=")
        .append_pair("allow_source", "true")
        .append_pair("allow_audio_only", "true")
        .append_pair("fast_bread", "true")
        .append_pair("low_latency", "true")
        .append_pair("p", &rand_p.to_string())
        .append_pair("player_backend", "mediaplayer")
        .append_pair("playlist_include_framerate", "true")
        .append_pair("reassignments_supported", "true")
        .append_pair("sig", &token.signature)
        .append_pair("supported_codecs", "h264")
        .append_pair("token", &token.value)
        .append_pair("cdm", "wv")
        .append_pair("player_version", "1.35.0");

    let resp = client
        .get(usher)
        .send()
        .await
        .context("Usher request failed")?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        bail!("Twitch channel '{channel}' is currently offline");
    }
    let master = resp
        .error_for_status()
        .context("Usher HTTP error")?
        .text()
        .await?;

    pick_variant(&master, quality)
        .ok_or_else(|| anyhow!("No playable HLS variants found for '{channel}'"))
}

#[derive(Debug)]
struct Variant {
    bandwidth: u64,
    resolution: String,
    video_name: String,
    url: String,
}

pub fn pick_variant(master_m3u8: &str, quality: &str) -> Option<String> {
    let lines: Vec<&str> = master_m3u8
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut variants = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with("#EXT-X-STREAM-INF:") {
            let inf = lines[i];
            let bw = extract_attr(inf, "BANDWIDTH")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let res = extract_attr(inf, "RESOLUTION").unwrap_or_default();
            let video = extract_attr(inf, "VIDEO")
                .unwrap_or_default()
                .trim_matches('"')
                .to_string();
            if let Some(url) = lines.get(i + 1) {
                if !url.starts_with('#') {
                    variants.push(Variant {
                        bandwidth: bw,
                        resolution: res,
                        video_name: video,
                        url: (*url).to_string(),
                    });
                    i += 1;
                }
            }
        }
        i += 1;
    }

    if variants.is_empty() {
        return None;
    }

    let q = quality.trim().to_lowercase();
    if q == "best" || q == "source" || q == "chunked" {
        variants.sort_by_key(|v| v.bandwidth);
        let best = variants.last()?;
        debug!(
            "Selected best variant: {} ({} bps, {})",
            best.video_name, best.bandwidth, best.resolution
        );
        return Some(best.url.clone());
    }

    if q == "worst" {
        let non_audio = variants
            .iter()
            .filter(|v| v.video_name != "audio_only")
            .min_by_key(|v| v.bandwidth);
        return non_audio
            .or_else(|| variants.iter().min_by_key(|v| v.bandwidth))
            .map(|v| v.url.clone());
    }

    // Match by video name or resolution height (e.g. "720p", "1080p")
    if let Some(found) = variants.iter().find(|v| {
        v.video_name.to_lowercase().contains(&q)
            || v.resolution
                .to_lowercase()
                .contains(q.trim_end_matches('p'))
    }) {
        return Some(found.url.clone());
    }

    variants.sort_by_key(|v| v.bandwidth);
    variants.last().map(|v| v.url.clone())
}

fn extract_attr(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=");
    let pos = line.find(&needle)?;
    let rest = &line[pos + needle.len()..];
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(stripped[..end].to_string())
    } else {
        let end = rest.find(',').unwrap_or(rest.len());
        Some(rest[..end].to_string())
    }
}

async fn resolve_via_streamlink(url: &str, quality: &str) -> Result<String> {
    let out = Command::new("streamlink")
        .args(["--twitch-low-latency", "--stream-url", "--", url, quality])
        .output()
        .await
        .context("Failed to invoke streamlink")?;
    if !out.status.success() {
        bail!(
            "streamlink failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.starts_with("http") {
        Ok(s)
    } else {
        bail!("streamlink returned unexpected output: {s}")
    }
}

async fn resolve_via_ytdlp(url: &str) -> Result<(String, String, bool)> {
    // YouTube's only file with both picture and sound is 360p. Its HLS goes up to 1080p.
    let is_youtube = Url::parse(url).is_ok_and(|u| youtube_id(&u).is_some());
    let format = if is_youtube {
        "bv*[protocol^=m3u8][vcodec^=avc1]/best[ext=mp4]/best"
    } else {
        "best[ext=mp4]/best"
    };
    let out = Command::new("yt-dlp")
        .args([
            "--no-warnings",
            "--no-playlist",
            "-f",
            format,
            "--print",
            "%(title)s",
            "--print",
            "%(url)s",
            "--print",
            "%(acodec)s %(manifest_url)s",
            "--",
            url,
        ])
        .output()
        .await
        .context("Failed to invoke yt-dlp")?;
    if !out.status.success() {
        bail!(
            "yt-dlp failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let title = lines.next().unwrap_or("Stream").to_string();
    let mut media_url = lines
        .next()
        .ok_or_else(|| anyhow!("yt-dlp returned no media URL"))?
        .to_string();
    // Picture only: the manifest it came from has the sound.
    if let Some(manifest) = lines.next().and_then(|l| l.strip_prefix("none http")) {
        media_url = format!("http{manifest}");
    }
    let is_hls = media_url.contains(".m3u8") || media_url.contains("/manifest/hls_");
    Ok((media_url, title, is_hls))
}

fn youtube_id(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let mut path = url.path_segments()?;
    let id = if host == "youtu.be" {
        path.next()?.to_string()
    } else if host == "youtube.com" || host.ends_with(".youtube.com") {
        match path.next()? {
            "watch" => url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
            "shorts" | "live" | "embed" => path.next()?.to_string(),
            _ => return None,
        }
    } else {
        return None;
    };
    (!id.is_empty()).then_some(id)
}

/// The video a browser tab at `url` is on, written the same way however the tab got there.
/// None for pages that only list videos, as far as we can tell from the address.
pub fn video_in_tab(url: &str) -> Option<String> {
    let mut url = Url::parse(url).ok()?;
    if let Some(id) = youtube_id(&url) {
        return Some(format!("https://www.youtube.com/watch?v={id}"));
    }
    let is_youtube = url.host_str().is_some_and(|h| h.ends_with("youtube.com"));
    if is_youtube || !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_fragment(None);
    Some(url.into())
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        None => String::new(),
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_twitch_channels() {
        assert_eq!(
            SourceSpec::new("https://www.twitch.tv/theo", "best").twitch_channel(),
            Some("theo".to_string())
        );
        assert_eq!(
            SourceSpec::new("twitch:Theo", "best").twitch_channel(),
            Some("theo".to_string())
        );
        assert_eq!(
            SourceSpec::new("theo", "best").twitch_channel(),
            Some("theo".to_string())
        );
        assert_eq!(
            SourceSpec::new("https://example.com/live.m3u8", "best").twitch_channel(),
            None
        );
    }

    #[test]
    fn names_the_video_in_a_tab() {
        let video = Some("https://www.youtube.com/watch?v=abc".to_string());
        for url in [
            "https://www.youtube.com/watch?v=abc&list=PL1&index=2&t=30s",
            "https://www.youtube.com/shorts/abc",
            "https://youtu.be/abc?si=x",
        ] {
            assert_eq!(video_in_tab(url), video);
        }
        assert_eq!(
            video_in_tab("https://www.youtube.com/results?search_query=v"),
            None
        );
        assert_eq!(video_in_tab("file:///etc/passwd"), None);
    }

    #[test]
    fn picks_best_variant() {
        let master = r#"#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720,VIDEO="720p30"
https://cdn.example/720.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=6000000,RESOLUTION=1920x1080,VIDEO="chunked"
https://cdn.example/1080.m3u8
"#;
        assert_eq!(
            pick_variant(master, "best").as_deref(),
            Some("https://cdn.example/1080.m3u8")
        );
        assert_eq!(
            pick_variant(master, "720p").as_deref(),
            Some("https://cdn.example/720.m3u8")
        );
    }
}
