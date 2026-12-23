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

  // 1. YouTube (watch, youtu.be, shorts, live, embed)
  const ytMatch =
    /(?:youtube\.com\/(?:watch\?(?:.*&)?v=|shorts\/|live\/|embed\/)|youtu\.be\/)([A-Za-z0-9_-]{11})/.exec(
      url
    );
  if (ytMatch && ytMatch[1]) {
    const id = ytMatch[1];
    return {
      url,
      title: `YouTube (${id})`,
      kind: "youtube",
      embedId: id,
    };
  }

  // 2. Twitch (video or live channel)
  const twitchVod = /twitch\.tv\/videos\/(\d+)/i.exec(url);
  if (twitchVod && twitchVod[1]) {
    return {
      url,
      title: `Twitch VOD #${twitchVod[1]}`,
      kind: "twitch",
      embedId: `video:${twitchVod[1]}`,
    };
  }
  const twitchChan = /twitch\.tv\/([A-Za-z0-9_]{2,30})(?:\/|$|\?)/i.exec(url);
  if (twitchChan && twitchChan[1] && twitchChan[1].toLowerCase() !== "videos") {
    return {
      url,
      title: `Twitch · ${twitchChan[1]}`,
      kind: "twitch",
      embedId: `channel:${twitchChan[1]}`,
    };
  }

  // 3. Vimeo
  const vimeoMatch = /vimeo\.com\/(?:video\/)?(\d+)/i.exec(url);
  if (vimeoMatch && vimeoMatch[1]) {
    return {
      url,
      title: `Vimeo #${vimeoMatch[1]}`,
      kind: "vimeo",
      embedId: vimeoMatch[1],
    };
  }

  // 4. HLS (.m3u8)
  const cleanPath = url.split("?")[0]?.toLowerCase() ?? "";
  if (cleanPath.endsWith(".m3u8")) {
    const file = cleanPath.split("/").pop() || "Live HLS Stream";
    return {
      url,
      title: file,
      kind: "hls",
      embedId: "",
    };
  }

  // 5. Direct video file (.mp4, .webm, .mov, .m4v, .mkv, .ogg)
  if (/\.(mp4|webm|mov|m4v|mkv|ogg)$/.test(cleanPath)) {
    const file = decodeURIComponent(url.split("?")[0]?.split("/").pop() || "Video");
    return {
      url,
      title: file,
      kind: "video",
      embedId: "",
    };
  }

  // 6. Fallback iframe embed
  const host = url.replace(/^https?:\/\//i, "").split("/")[0] || "Web Stream";
  return {
    url,
    title: host,
    kind: "iframe",
    embedId: "",
  };
}
