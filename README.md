# 0cast

Ultra-low-latency Rust Chromecast streamer with a chunked stream-through LL-HLS engine and native Cast v2 TLS controller.

## Why 0cast?

- **Sub-4s glass-to-glass Twitch casting:** Native Rust Twitch GQL + Usher resolver (`low_latency=true`, `fast_bread=true`) paired with a chunked stream-through HLS proxy that forwards live `#EXT-X-TWITCH-PREFETCH` bytes to the TV *as they arrive* instead of waiting for full segments.
- **Zero middleman stalls:** Proactive background token refresh (every 7.5 min, before Twitch's ~10 min playlist expiry), `#EXT-X-DISCONTINUITY` preservation, and a bounded RAM ring buffer.
- **Universal sources:** Native Twitch resolver (no Python/streamlink required), direct `.m3u8`/`.mp4` URLs, local media files, plus automatic `yt-dlp` / `streamlink` fallback for YouTube, Kick, and other sites.
- **Native Cast v2 TLS client:** Direct protobuf-over-TLS on port `8009` with heartbeat, media status monitoring, auto-recast on drop/stall, and fast async LAN TV discovery.

## Usage

```bash
# Discover Chromecast / Google TV devices on a subnet
0cast scan --subnet 192.168.0

# Ultra-low-latency Twitch cast (chunked stream-through LL-HLS proxy + keeper)
0cast play https://www.twitch.tv/theo --tv 192.168.0.14 --bind 192.168.0.15:8787 --keep

# Ultra-aggressive 2-segment + live prefetch mode (~2-3s latency)
0cast play theo --tv 192.168.0.14 --bind 192.168.0.15:8787 --window 2 --prefetch --keep

# Direct Twitch cast (no proxy)
0cast play theo --tv 192.168.0.14 --direct --keep

# Cast any YouTube / HLS / MP4 URL or local file
0cast play https://example.com/live.m3u8 --tv 192.168.0.14 --bind 192.168.0.15:8787

# Check TV status, set volume, or stop
0cast status --tv 192.168.0.14
0cast volume 0.35 --tv 192.168.0.14
0cast stop --tv 192.168.0.14
```
