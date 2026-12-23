export type MediaKind = "idle" | "youtube" | "twitch" | "vimeo" | "hls" | "video" | "iframe";

export interface ParsedMedia {
  url: string;
  title: string;
  kind: MediaKind;
  embedId: string;
}

export function normalizeRoomCode(raw: string): string {
  return raw.replace(/[^0-9A-Za-z]/g, "").toUpperCase().slice(0, 6);
}

export function generateRoomCode(): string {
  const n = Math.floor(1000 + Math.random() * 9000);
  return String(n);
}

export function parseCastUrl(rawInput: string): ParsedMedia | null {
  const trimmed = rawInput.trim();
  if (!trimmed) return null;

  const url = /^https?:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`;
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  const host = parsed.hostname.toLowerCase();
  const path = parsed.pathname;
  const isOn = (site: string) => host === site || host.endsWith(`.${site}`);

  // 1. YouTube (watch, youtu.be, shorts, live, embed)
  const ytId = isOn("youtu.be")
    ? path.slice(1).split("/")[0]
    : isOn("youtube.com")
      ? parsed.searchParams.get("v") || /^\/(?:shorts|live|embed)\/([^/]+)/.exec(path)?.[1]
      : undefined;
  if (ytId && /^[A-Za-z0-9_-]{11}$/.test(ytId)) {
    return { url, title: `YouTube (${ytId})`, kind: "youtube", embedId: ytId };
  }

  // 2. Twitch (video or live channel)
  if (isOn("twitch.tv")) {
    const vod = /^\/videos\/(\d+)/i.exec(path)?.[1];
    if (vod) {
      return { url, title: `Twitch VOD #${vod}`, kind: "twitch", embedId: `video:${vod}` };
    }
    const channel = /^\/([A-Za-z0-9_]{2,30})(?:\/|$)/.exec(path)?.[1];
    if (channel && channel.toLowerCase() !== "videos") {
      return { url, title: `Twitch · ${channel}`, kind: "twitch", embedId: `channel:${channel}` };
    }
  }

  // 3. Vimeo
  const vimeoId = isOn("vimeo.com") ? /^\/(?:video\/)?(\d+)/.exec(path)?.[1] : undefined;
  if (vimeoId) {
    return { url, title: `Vimeo #${vimeoId}`, kind: "vimeo", embedId: vimeoId };
  }

  // 4. HLS and direct video files
  let file = path.split("/").pop() || "Video";
  try {
    file = decodeURIComponent(file);
  } catch {}
  if (/\.m3u8$/i.test(path)) return { url, title: file, kind: "hls", embedId: "" };
  if (/\.(mp4|webm|mov|m4v|mkv|ogg)$/i.test(path)) {
    return { url, title: file, kind: "video", embedId: "" };
  }

  // 5. Fallback iframe embed
  return { url, title: host, kind: "iframe", embedId: "" };
}
