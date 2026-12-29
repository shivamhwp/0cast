# 0cast

Cast Twitch streams, video links and local files from your computer to a Chromecast or Android TV, from the browser or the terminal.

## Install

```bash
cargo install --path .
```

YouTube, Kick and most other sites also need [`yt-dlp`](https://github.com/yt-dlp/yt-dlp) (`brew install yt-dlp`).

## From the browser

```bash
0cast serve
```

Leave that running, open <https://0cast.lakebed.app> on the same computer and press **connect**. Pick the TV, paste a link and cast. The browser may ask to allow local network access the first time.

To cast what's already playing in an [Ardia](https://github.com/ardia-browser/ardia) tab, pick it under **cast a tab**. The tab pauses and the TV plays the video itself, from the same spot. When the tab moves to another video, the TV does too. When the TV finishes a YouTube video, the tab moves on the way it normally would: the playlist's next, autoplay, or nothing if autoplay is off.

`serve` listens on `127.0.0.1:8786` and only answers the 0cast site. The TV loads the video from this computer on port `8787`, so keep the computer on while you watch.

The site also works without `serve`: open it in a TV's own browser, choose **open tv mode**, and pair it with the code.

## From the terminal

```bash
0cast scan                      # TVs on this network
0cast play theo --keep          # Twitch channel; recasts if playback stalls
0cast play https://example.com/live.m3u8
0cast play ~/Movies/clip.mp4
0cast play theo --low-latency   # closer to live; goes back to normal if the TV stalls
0cast status
0cast volume 0.35
0cast stop
```

With one TV on the network there is nothing else to set. With several, add `--tv "living room"` or `--tv 192.168.0.14`. `0cast play --help` lists the rest, such as `--quality 720p`.

## How it works

- **Twitch:** resolved natively, without streamlink. A local HLS proxy downloads each segment ahead of time and serves it with a `Content-Length`, which Android TV needs. If Twitch drops the session, the proxy opens a new one and keeps the playlist numbering going so the TV doesn't notice.
- **Low latency:** `--low-latency` sends the stream as one continuous MP4, passed on while Twitch is still encoding it, instead of a playlist the TV has to buffer several segments of. Needs `ffmpeg`; the video isn't re-encoded. If the TV stalls or refuses it, 0cast goes back to the playlist.
- **YouTube:** played in up to 1080p. The TV gets it through this computer, because YouTube doesn't let TVs load it directly.
- **Other live HLS:** goes through the same proxy. Recordings, encrypted streams and fMP4 are loaded by the TV itself, so the host has to allow that (CORS).
- **Playback:** a native Cast v2 client watches the TV. It steps aside when someone opens another app or stops playback, and closes the player when the stream ends.

Latency depends on the TV's player and has not been measured.

## Site

`site/` is the [Lakebed](https://docs.lakebed.dev) app behind 0cast.lakebed.app.

```bash
cd site
npx lakebed dev       # then: 0cast serve --origin http://localhost:3000
npx lakebed deploy
```
