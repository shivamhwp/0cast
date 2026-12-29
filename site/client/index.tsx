import { createClient, Route, Router, Routes } from "lakebed/client";
import { useEffect, useRef, useState } from "preact/hooks";
import type app from "../server";
import { generateRoomCode, normalizeRoomCode } from "../shared/media";
import { type AgentCommand, useAgent } from "./agent";

const client = createClient<typeof app>();

const STORAGE_REMOTE_CODE = "0cast_remote_code";
const STORAGE_SAVED_CODES = "0cast_saved_codes";
const STORAGE_TV_CODE = "0cast_tv_code";
const STORAGE_TV_NAME = "0cast_tv_name";
const STORAGE_THEME = "0cast_theme";
const STORAGE_LOCAL_TV = "0cast_local_tv";
const STORAGE_LOCAL_RECENT = "0cast_local_recent";
const STORAGE_QUALITY = "0cast_quality";
const STORAGE_LOW_LATENCY = "0cast_low_latency";
const QUALITIES = ["best", "1080p", "720p", "480p"];

type ThemeMode = "system" | "dark" | "light";
type ViewKey = "cast" | "recent" | "tv";

interface DiscoveredTv {
  code: string;
  name: string;
  sameWifi: boolean;
  online: boolean;
  playing: boolean;
  title: string;
  kind: string;
  lastSeenAt: number;
}

const MCLI_CSS = `
@font-face {
  font-family: "Geist";
  font-style: normal;
  font-weight: 100 900;
  font-display: block;
  src: url("https://cdn.jsdelivr.net/npm/geist@1.7.2/dist/fonts/geist-sans/Geist-Variable.woff2") format("woff2");
}
@font-face {
  font-family: "Geist Mono";
  font-style: normal;
  font-weight: 100 900;
  font-display: block;
  src: url("https://cdn.jsdelivr.net/npm/geist@1.7.2/dist/fonts/geist-mono/GeistMono-Variable.woff2") format("woff2");
}
@font-face {
  font-family: "Departure Mono";
  font-style: normal;
  font-weight: 400;
  font-display: block;
  src: url("https://cdn.jsdelivr.net/gh/rektdeckard/departure-mono@v1.500/public/assets/DepartureMono-1.500.woff2") format("woff2");
}

:root {
  --radius: 0;
  --radius-sm: 0;
  --radius-md: 0;
  --text: 14px;
  --text-sm: 12.5px;
  --font-sans: "Geist", ui-sans-serif, system-ui, sans-serif;
  --font-mono: "Geist Mono", ui-monospace, monospace;
  --focus-ring: 0 0 0 3px color-mix(in oklab, var(--ring) 50%, transparent);
  --shadow-xs: 0 1px 2px 0 rgb(0 0 0 / 0.05);
  color-scheme: light;
  --background: oklch(0.99 0 0);
  --foreground: oklch(0.21 0.006 285.9);
  --card: oklch(1 0 0);
  --primary: oklch(0.21 0.006 285.9);
  --primary-foreground: oklch(0.985 0 0);
  --secondary: oklch(0.967 0.001 286.4);
  --secondary-foreground: oklch(0.21 0.006 285.9);
  --muted-foreground: oklch(0.552 0.016 285.9);
  --accent: oklch(0.967 0.001 286.4);
  --accent-foreground: oklch(0.21 0.006 285.9);
  --destructive: oklch(0.577 0.245 27.325);
  --border: oklch(0.92 0.004 286.3);
  --border-soft: oklch(0.94 0.003 286.3);
  --input: oklch(0.87 0.006 286.3);
  --ring: oklch(0.705 0.015 286.1);
  --ok: oklch(0.627 0.17 149.2);
  --warn: oklch(0.769 0.165 70.1);
}

.dark {
  color-scheme: dark;
  --background: #0a0a0a;
  --foreground: #f5f5f5;
  --card: #111111;
  --primary: #ededed;
  --primary-foreground: #111111;
  --secondary: rgb(255 255 255 / 0.07);
  --secondary-foreground: #f5f5f5;
  --muted-foreground: #8d8d8d;
  --accent: rgb(255 255 255 / 0.045);
  --accent-foreground: #f5f5f5;
  --destructive: oklch(0.704 0.191 22.216);
  --border: rgb(255 255 255 / 0.075);
  --border-soft: rgb(255 255 255 / 0.055);
  --input: rgb(255 255 255 / 0.11);
  --ring: #6b6b6b;
  --ok: #34c759;
  --warn: #f5a524;
}

@media (prefers-color-scheme: dark) {
  :root:not(.light) {
    color-scheme: dark;
    --background: #0a0a0a;
    --foreground: #f5f5f5;
    --card: #111111;
    --primary: #ededed;
    --primary-foreground: #111111;
    --secondary: rgb(255 255 255 / 0.07);
    --secondary-foreground: #f5f5f5;
    --muted-foreground: #8d8d8d;
    --accent: rgb(255 255 255 / 0.045);
    --accent-foreground: #f5f5f5;
    --destructive: oklch(0.704 0.191 22.216);
    --border: rgb(255 255 255 / 0.075);
    --border-soft: rgb(255 255 255 / 0.055);
    --input: rgb(255 255 255 / 0.11);
    --ring: #6b6b6b;
    --ok: #34c759;
    --warn: #f5a524;
  }
}

html, body {
  width: 100%;
  height: 100%;
  min-width: 320px;
  margin: 0;
  overflow: hidden;
  overscroll-behavior: none;
  color: var(--foreground);
  background: var(--background);
}
body, button, input, select { font-family: var(--font-sans); }
body { font-size: var(--text); line-height: 1.5; text-transform: lowercase; -webkit-font-smoothing: antialiased; }
button, select { text-transform: inherit; }
input, textarea, code, pre, .value { text-transform: none; }
* { box-sizing: border-box; }
button, input, select { font-size: inherit; color: inherit; }
code, .mono { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
code { font-size: 13px; }
h1, h2, h3, h4, p { margin: 0; }
a { color: inherit; }
::selection { color: var(--primary-foreground); background: var(--primary); }

/* mcli shell */
.app { --ink-2: color-mix(in oklab, var(--foreground) 62%, transparent); display: grid; grid-template-columns: 200px minmax(0, 1fr); height: 100dvh; }
.rail { display: flex; min-height: 0; flex-direction: column; gap: 16px; padding: 20px 16px; overflow-y: auto; overscroll-behavior: none; }
.rail-brand { display: flex; align-items: baseline; gap: 8px; color: inherit; text-decoration: none; cursor: pointer; }
.brand-mark { font-family: "Departure Mono", var(--font-mono); font-size: 14px; }
.rail-device { color: var(--muted-foreground); font-family: var(--font-mono); font-size: 12px; }
.rail-nav { display: flex; flex-direction: column; gap: 2px; }
.rail-link { position: relative; display: flex; align-items: center; padding: 2px 0 2px 12px; border: 0; background: transparent; color: var(--ink-2); font-size: 14px; line-height: 20px; text-align: left; text-decoration: none; cursor: pointer; outline: none; transition: color .15s; }
.rail-link::before { content: ""; position: absolute; top: 50%; left: 0; width: 1px; height: 14px; background: var(--foreground); opacity: 0; transform: translateY(-50%); transition: opacity .15s; }
.rail-link:hover, .rail-link[aria-current="page"] { color: var(--foreground); }
.rail-link[aria-current="page"] { font-weight: 500; }
.rail-link[aria-current="page"]::before { opacity: 1; }
.rail-link:focus-visible { box-shadow: var(--focus-ring); }
.rail-foot { margin-top: auto; display: flex; flex-direction: column; gap: 8px; }

.main { min-width: 0; min-height: 0; overflow-y: auto; overscroll-behavior: none; scrollbar-width: thin; scrollbar-color: var(--muted-foreground) transparent; }
.page { display: flex; width: 100%; max-width: 960px; flex-direction: column; gap: 24px; padding: 20px 24px 48px; }
.page-intro { display: grid; max-width: 720px; gap: 4px; }
.page-title { font-size: 16px; font-weight: 600; line-height: 1.4; }
.page-subtitle { color: var(--ink-2); font-size: 14px; line-height: 1.5; }

.settings-section { display: grid; gap: 8px; }
.settings-section-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; min-height: 24px; }
.settings-section-title { display: flex; align-items: center; gap: 8px; color: var(--muted-foreground); font-family: var(--font-mono); font-size: 12px; font-weight: 400; }
.settings-group { overflow: hidden; border: 1px solid var(--border); background: var(--background); }
.settings-row { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, auto); align-items: center; gap: 8px 24px; padding: 10px 14px; border-top: 1px solid var(--border-soft); }
.settings-row:first-child { border-top: 0; }
button.settings-row { width: 100%; border-left: 0; border-right: 0; border-bottom: 0; background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer; outline: none; transition: background-color .12s; }
button.settings-row:hover { background: var(--accent); }
button.settings-row[data-active="true"] { background: var(--accent); }
.settings-row-text { display: grid; min-width: 0; gap: 2px; }
.settings-row-title { display: flex; min-width: 0; min-height: 20px; align-items: center; gap: 8px; font-size: 14px; font-weight: 500; line-height: 20px; }
.settings-row-desc { max-width: 40rem; color: var(--muted-foreground); font-size: 13px; line-height: 1.45; overflow-wrap: anywhere; }
.settings-row-control { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: 8px; }
.settings-row-stack { display: flex; flex-direction: column; gap: 10px; padding: 12px 14px; border-top: 1px solid var(--border-soft); }
.settings-row-stack:first-child { border-top: 0; }

/* Inputs & Buttons */
.mcli-input {
  height: 32px; padding: 0 10px; border: 1px solid var(--input); border-radius: 0;
  background: var(--background); color: var(--foreground); font-size: 13.5px; outline: none;
  transition: border-color .15s, box-shadow .15s;
}
.mcli-input:focus { border-color: var(--ring); box-shadow: var(--focus-ring); }
.mcli-input.mono { font-family: var(--font-mono); font-size: 13px; }

.btn {
  display: inline-flex; flex: 0 0 auto; align-items: center; justify-content: center; gap: 6px;
  height: 32px; padding: 0 12px; border: 1px solid transparent; border-radius: 0;
  font-size: 13.5px; font-weight: 500; line-height: 1; white-space: nowrap; cursor: pointer; outline: none;
  text-decoration: none;
  transition: color .15s, background-color .15s, border-color .15s;
}
.btn:disabled { pointer-events: none; opacity: .45; }
.btn[data-variant="default"] { background: var(--primary); color: var(--primary-foreground); }
.btn[data-variant="default"]:hover { background: color-mix(in oklab, var(--primary) 88%, transparent); }
.btn[data-variant="outline"] { border-color: var(--border); background: var(--background); color: var(--foreground); }
.btn[data-variant="outline"]:hover { background: var(--accent); }
.btn[data-variant="ghost"] { background: transparent; color: var(--muted-foreground); }
.btn[data-variant="ghost"]:hover { background: var(--accent); color: var(--foreground); }
.btn[data-variant="destructive"] { border-color: color-mix(in oklab, var(--destructive) 40%, transparent); background: transparent; color: var(--destructive); }
.btn[data-variant="destructive"]:hover { background: color-mix(in oklab, var(--destructive) 12%, transparent); }
.btn[data-size="xs"] { height: 26px; padding: 0 8px; font-size: 12px; }
.btn:focus-visible { box-shadow: var(--focus-ring); }
button.settings-row:focus-visible { box-shadow: inset 0 0 0 2px var(--ring); }
.w-full { width: 100%; }

.dot { display: inline-block; width: 7px; height: 7px; flex: 0 0 auto; background: var(--muted-foreground); }
.dot[data-tone="ok"] { background: var(--ok); }
.dot[data-tone="warn"] { background: var(--warn); }

.badge {
  display: inline-flex; align-items: center; gap: 5px; height: 20px; padding: 0 6px;
  border: 1px solid var(--border); font-family: var(--font-mono); font-size: 11px; color: var(--muted-foreground);
}
.badge[data-tone="ok"] { border-color: color-mix(in oklab, var(--ok) 40%, transparent); color: var(--ok); }
.badge[data-tone="warn"] { border-color: color-mix(in oklab, var(--warn) 40%, transparent); color: var(--warn); }

.status-bar { font-family: var(--font-mono); font-size: 12px; color: var(--muted-foreground); }

/* TV Standby */
.tv-standby { display: flex; height: 100dvh; width: 100%; align-items: center; justify-content: center; padding: 24px; background: var(--background); color: var(--foreground); }
.tv-card { display: flex; width: 100%; max-width: 520px; flex-direction: column; gap: 20px; }
.tv-code-box { display: flex; align-items: center; justify-content: center; padding: 36px 24px; border: 1px solid var(--border); background: var(--card); font-family: "Departure Mono", var(--font-mono); font-size: 64px; letter-spacing: 0.24em; line-height: 1; }

@media (max-width: 720px) {
  .app { grid-template-columns: 1fr; grid-template-rows: auto 1fr; }
  .rail { flex-direction: row; flex-wrap: wrap; align-items: center; justify-content: space-between; padding: 12px 16px; border-bottom: 1px solid var(--border); }
  .rail-nav { flex-direction: row; gap: 12px; }
  .rail-link { padding: 2px 0; }
  .rail-link::before { display: none; }
  .rail-foot { margin-top: 0; flex-direction: row; }
  .page { padding: 16px; }
  .settings-row { grid-template-columns: 1fr; }
  .settings-row-control { justify-content: flex-start; }
}
`;

function getOrCreateTvCode(): string {
  if (typeof window === "undefined") return "4829";
  const params = new URLSearchParams(window.location.search);
  const fromQuery = normalizeRoomCode(params.get("code") ?? "");
  if (fromQuery.length >= 4) {
    window.localStorage.setItem(STORAGE_TV_CODE, fromQuery);
    return fromQuery;
  }
  const saved = normalizeRoomCode(window.localStorage.getItem(STORAGE_TV_CODE) ?? "");
  if (saved.length >= 4) return saved;
  const fresh = generateRoomCode();
  window.localStorage.setItem(STORAGE_TV_CODE, fresh);
  return fresh;
}

function getSavedTvName(): string {
  if (typeof window === "undefined") return "living room tv";
  return window.localStorage.getItem(STORAGE_TV_NAME) || "living room tv";
}

function getSavedRemoteCode(): string {
  if (typeof window === "undefined") return "";
  const params = new URLSearchParams(window.location.search);
  const fromQuery = normalizeRoomCode(params.get("code") ?? "");
  if (fromQuery.length >= 4) {
    window.localStorage.setItem(STORAGE_REMOTE_CODE, fromQuery);
    return fromQuery;
  }
  return normalizeRoomCode(window.localStorage.getItem(STORAGE_REMOTE_CODE) ?? "");
}

function getSavedCodes(): string[] {
  if (typeof window === "undefined") return [];
  try {
    const raw = window.localStorage.getItem(STORAGE_SAVED_CODES);
    const parsed = raw ? (JSON.parse(raw) as unknown) : [];
    if (Array.isArray(parsed)) {
      return parsed.map((x) => normalizeRoomCode(String(x))).filter((c) => c.length >= 4);
    }
  } catch {}
  return [];
}

function addSavedCode(code: string): string[] {
  const clean = normalizeRoomCode(code);
  const next = [clean, ...getSavedCodes().filter((c) => c !== clean)].slice(0, 10);
  window.localStorage.setItem(STORAGE_SAVED_CODES, JSON.stringify(next));
  return next;
}

function getLocalRecent(): string[] {
  try {
    const parsed = JSON.parse(window.localStorage.getItem(STORAGE_LOCAL_RECENT) || "[]") as unknown;
    return Array.isArray(parsed) ? parsed.map(String) : [];
  } catch {
    return [];
  }
}

function clock(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const mm = String(Math.floor(s / 60) % 60).padStart(h ? 2 : 1, "0");
  return `${h ? `${h}:` : ""}${mm}:${String(s % 60).padStart(2, "0")}`;
}

function useTheme(): [ThemeMode, (m: ThemeMode) => void] {
  const [theme, setThemeState] = useState<ThemeMode>(() => {
    if (typeof window === "undefined") return "dark";
    const saved = window.localStorage.getItem(STORAGE_THEME);
    return saved === "light" || saved === "dark" || saved === "system" ? saved : "dark";
  });

  useEffect(() => {
    const root = document.documentElement;
    root.classList.remove("dark", "light");
    if (theme === "dark") root.classList.add("dark");
    if (theme === "light") root.classList.add("light");
    window.localStorage.setItem(STORAGE_THEME, theme);
  }, [theme]);

  return [theme, setThemeState];
}

// ============================================================
// TV RECEIVER VIEW (/?tv=1)
// ============================================================
function TvReceiverPage() {
  useTheme();
  const [code, setCode] = useState<string>(() => getOrCreateTvCode());
  const [tvName, setTvName] = useState<string>(() => getSavedTvName());
  const [netLabel, setNetLabel] = useState<string>("");
  const [hud, setHud] = useState<string>("");
  const [hlsReady, setHlsReady] = useState<boolean>(false);

  const ensureRoom = client.useMutation("ensureRoom");
  const room = client.useQuery("room", { code });

  const videoRef = useRef<HTMLVideoElement>(null);
  const ytRef = useRef<HTMLIFrameElement>(null);
  const lastSeekSeq = useRef<string>("");
  const hlsInstanceRef = useRef<{ destroy: () => void } | null>(null);

  // Register TV & send presence heartbeat every 12s so Macs/phones on the same Wi-Fi auto-discover it
  useEffect(() => {
    document.title = `0cast / ${tvName} (${code})`;
    void ensureRoom({ code, name: tvName });

    let cancelled = false;
    async function beat() {
      try {
        const res = await fetch("/api/tv/heartbeat", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ code, name: tvName }),
        });
        if (!cancelled && res.ok) {
          const data = (await res.json()) as { netId?: string };
          if (data.netId) setNetLabel(data.netId);
        }
      } catch {}
    }

    void beat();
    const timer = setInterval(() => void beat(), 12_000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [code, tvName]);

  useEffect(() => {
    if (room?.kind !== "hls" || hlsReady) return;
    if ((window as unknown as { Hls?: unknown }).Hls) {
      setHlsReady(true);
      return;
    }
    const script = document.createElement("script");
    script.src = "https://cdn.jsdelivr.net/npm/hls.js@1";
    script.onload = () => setHlsReady(true);
    document.head.appendChild(script);
  }, [room?.kind, hlsReady]);

  useEffect(() => {
    const v = videoRef.current;
    if (!v || !room || !room.url) return;
    if (room.kind !== "video" && room.kind !== "hls") return;

    if (hlsInstanceRef.current) {
      hlsInstanceRef.current.destroy();
      hlsInstanceRef.current = null;
    }

    if (room.kind === "hls") {
      const HlsCtor = (
        window as unknown as {
          Hls?: {
            isSupported: () => boolean;
            new (): {
              loadSource: (u: string) => void;
              attachMedia: (el: HTMLVideoElement) => void;
              destroy: () => void;
            };
          };
        }
      ).Hls;

      if (v.canPlayType("application/vnd.apple.mpegurl")) {
        v.src = room.url;
        void v.play().catch(() => {});
      } else if (HlsCtor && HlsCtor.isSupported()) {
        const hls = new HlsCtor();
        hls.loadSource(room.url);
        hls.attachMedia(v);
        hlsInstanceRef.current = hls;
        void v.play().catch(() => {});
      } else {
        v.src = room.url;
        void v.play().catch(() => {});
      }
    } else {
      v.src = room.url;
      void v.play().catch(() => {});
    }

    setHud(room.title);
    const t = setTimeout(() => setHud(""), 3000);
    return () => {
      clearTimeout(t);
      hlsInstanceRef.current?.destroy();
      hlsInstanceRef.current = null;
    };
  }, [room?.playSeq, room?.url, room?.kind, hlsReady]);

  useEffect(() => {
    if (!room || !room.url) return;
    if (room.kind === "video" || room.kind === "hls") {
      const v = videoRef.current;
      if (v) {
        v.muted = room.muted;
        if (room.paused && !v.paused) v.pause();
        if (!room.paused && v.paused) void v.play().catch(() => {});
      }
    } else if (room.kind === "youtube") {
      const win = ytRef.current?.contentWindow;
      if (win) {
        win.postMessage(
          JSON.stringify({
            event: "command",
            func: room.paused ? "pauseVideo" : "playVideo",
            args: [],
          }),
          "*"
        );
        win.postMessage(
          JSON.stringify({
            event: "command",
            func: room.muted ? "mute" : "unMute",
            args: [],
          }),
          "*"
        );
      }
    }
  }, [room?.paused, room?.muted, room?.kind, room?.url, hlsReady]);

  useEffect(() => {
    if (!room || room.seekSeq === 0 || `${code}:${room.seekSeq}` === lastSeekSeq.current) return;
    lastSeekSeq.current = `${code}:${room.seekSeq}`;
    const delta = room.seekDelta;
    if (room.kind === "video" || room.kind === "hls") {
      const v = videoRef.current;
      if (v) v.currentTime = Math.max(0, (v.currentTime || 0) + delta);
    }
    setHud(`${delta >= 0 ? "+" : ""}${delta}s`);
    const t = setTimeout(() => setHud(""), 2000);
    return () => clearTimeout(t);
  }, [room?.seekSeq]);

  const origin = typeof window !== "undefined" ? window.location.origin : "https://0cast.lakebed.app";
  const host = typeof window !== "undefined" ? window.location.hostname : "0cast.lakebed.app";

  function newCode() {
    const fresh = generateRoomCode();
    window.localStorage.setItem(STORAGE_TV_CODE, fresh);
    setCode(fresh);
  }

  if (room && room.url && room.kind !== "idle") {
    return (
      <div style={{ position: "fixed", inset: 0, background: "#000", display: "flex", flexDirection: "column" }}>
        {room.kind === "youtube" && room.embedId ? (
          <iframe
            key={room.playSeq}
            ref={ytRef}
            style={{ width: "100%", height: "100%", border: 0 }}
            src={`https://www.youtube.com/embed/${room.embedId}?autoplay=1&rel=0&playsinline=1&enablejsapi=1&mute=${room.muted ? 1 : 0}`}
            allow="autoplay; fullscreen; encrypted-media; picture-in-picture"
            allowFullScreen
          />
        ) : room.kind === "twitch" && room.embedId ? (
          <iframe
            key={room.playSeq}
            style={{ width: "100%", height: "100%", border: 0 }}
            src={
              room.embedId.startsWith("video:")
                ? `https://player.twitch.tv/?video=${room.embedId.slice(6)}&parent=${host}&autoplay=true`
                : `https://player.twitch.tv/?channel=${room.embedId.slice(8)}&parent=${host}&autoplay=true`
            }
            allow="autoplay; fullscreen"
            allowFullScreen
          />
        ) : room.kind === "vimeo" && room.embedId ? (
          <iframe
            key={room.playSeq}
            style={{ width: "100%", height: "100%", border: 0 }}
            src={`https://player.vimeo.com/video/${room.embedId}?autoplay=1`}
            allow="autoplay; fullscreen; picture-in-picture"
            allowFullScreen
          />
        ) : room.kind === "video" || room.kind === "hls" ? (
          <video
            ref={videoRef}
            style={{ width: "100%", height: "100%", objectFit: "contain", background: "#000" }}
            controls
            autoPlay
            playsInline
          />
        ) : (
          <iframe
            key={room.playSeq}
            style={{ width: "100%", height: "100%", border: 0, background: "#000" }}
            src={room.url}
            allow="autoplay; fullscreen"
            allowFullScreen
          />
        )}

        <div
          style={{
            position: "fixed",
            top: 16,
            left: 16,
            pointerEvents: "none",
            display: "flex",
            alignItems: "center",
            gap: 8,
            padding: "6px 10px",
            border: "1px solid rgb(255 255 255 / 0.14)",
            background: "rgb(10 10 10 / 0.78)",
            color: "#f5f5f5",
            fontFamily: "var(--font-mono)",
            fontSize: 12,
          }}
        >
          <span className="dot" data-tone="ok" />
          <span className="brand-mark" style={{ fontSize: 12 }}>0cast</span>
          <span className="value" style={{ color: "#8d8d8d" }}>{tvName} · {code}</span>
          {hud ? <span className="value">· {hud}</span> : null}
        </div>
      </div>
    );
  }

  return (
    <main className="tv-standby">
      <div className="tv-card">
        <div className="page-intro">
          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            <span className="dot" data-tone="ok" />
            <span className="brand-mark">0cast</span>
            <span className="rail-device">tv receiver</span>
            {netLabel ? <span className="badge" data-tone="ok">discoverable on wifi</span> : null}
          </div>
          <h1 className="page-title" style={{ marginTop: 6 }}>waiting for stream</h1>
          <p className="page-subtitle">
            open <code className="value">{origin}</code> on your mac or phone — this tv appears automatically on the same wifi, or pair from another wifi with this code.
          </p>
        </div>

        <div className="tv-code-box value">{code}</div>

        <div className="settings-group">
          <div className="settings-row">
            <div className="settings-row-text">
              <div className="settings-row-title">tv name</div>
              <div className="settings-row-desc">shown on your mac/phone when discovered.</div>
            </div>
            <div className="settings-row-control">
              <input
                className="mcli-input"
                style={{ width: 160 }}
                value={tvName}
                onInput={(e) => {
                  const val = (e.currentTarget as HTMLInputElement).value;
                  setTvName(val);
                  window.localStorage.setItem(STORAGE_TV_NAME, val);
                }}
              />
            </div>
          </div>
          <div className="settings-row">
            <div className="settings-row-text">
              <div className="settings-row-title">room code</div>
              <div className="settings-row-desc">video starts full-screen automatically when cast.</div>
            </div>
            <div className="settings-row-control">
              <button type="button" className="btn" data-variant="outline" onClick={newCode}>
                new code
              </button>
              <a href={`/?code=${code}`} className="btn" data-variant="default">
                remote mode
              </a>
            </div>
          </div>
        </div>
      </div>
    </main>
  );
}

// ============================================================
// REMOTE CAST SHELL (/) — Exact mcli.lakebed.app design system
// ============================================================
function RemoteCastPage() {
  const [theme, setTheme] = useTheme();
  const [view, setView] = useState<ViewKey>("cast");
  const [roomCode, setRoomCode] = useState<string>(() => getSavedRemoteCode());
  const [savedCodes, setSavedCodes] = useState<string[]>(() => {
    const initial = getSavedRemoteCode();
    const list = getSavedCodes();
    return initial && !list.includes(initial) ? [initial, ...list] : list;
  });
  const [codeDraft, setCodeDraft] = useState<string>("");
  const [linkInput, setLinkInput] = useState<string>("");
  const [statusMsg, setStatusMsg] = useState<string>("");
  const [isCasting, setIsCasting] = useState<boolean>(false);
  const [discoveredTvs, setDiscoveredTvs] = useState<DiscoveredTv[]>([]);
  const [isScanning, setIsScanning] = useState<boolean>(false);

  // TVs this computer casts to directly, through `0cast serve`
  const agent = useAgent();
  const [localIp, setLocalIp] = useState<string>(() => window.localStorage.getItem(STORAGE_LOCAL_TV) || "");
  const [localRecent, setLocalRecent] = useState<string[]>(() => getLocalRecent());
  const [quality, setQuality] = useState<string>(() => window.localStorage.getItem(STORAGE_QUALITY) || "best");
  const [lowLatency, setLowLatency] = useState<boolean>(() => window.localStorage.getItem(STORAGE_LOW_LATENCY) === "1");
  const localTv = agent.tvs.find((t) => t.ip === localIp);
  const session = agent.session;
  // A paired TV was chosen by hand, so don't switch away from it
  const pickedRoom = useRef(false);
  const sessionTv = session ? agent.tvs.find((t) => t.ip === session.tv)?.name || session.tv : "";

  useEffect(() => {
    // Nothing usable picked yet, or the picked TV got a new address and it's the only one here.
    const [first] = agent.tvs;
    if (pickedRoom.current) return;
    const pairedOnline = discoveredTvs.some((t) => t.code === roomCode && t.online);
    if (first && !localTv && (localIp ? agent.tvs.length === 1 : !pairedOnline)) selectLocalTv(first.ip);
  }, [agent.tvs.map((t) => t.ip).join(","), localIp, roomCode]);

  function selectLocalTv(ip: string) {
    pickedRoom.current = !ip;
    setLocalIp(ip);
    window.localStorage.setItem(STORAGE_LOCAL_TV, ip);
  }

  async function controlLocal(command: AgentCommand) {
    try {
      await agent.control(command);
      setStatusMsg("");
    } catch (e) {
      setStatusMsg(e instanceof Error ? e.message : String(e));
    }
  }

  async function rescan() {
    setIsScanning(true);
    await Promise.allSettled([scanTvs(), agent.connected ? agent.scan() : null]);
    setIsScanning(false);
  }

  const room = client.useQuery("room", { code: roomCode });
  const history = client.useQuery("history", { code: roomCode });

  const ensureRoom = client.useMutation("ensureRoom");
  const castLink = client.useMutation("castLink");
  const togglePause = client.useMutation("togglePause");
  const toggleMute = client.useMutation("toggleMute");
  const seekRelative = client.useMutation("seekRelative");
  const stopCast = client.useMutation("stopCast");

  useEffect(() => {
    document.title = `0cast / ${view}`;
  }, [view]);

  // Auto-discover TVs on same Wi-Fi + check live status of saved/remote TVs
  async function scanTvs(codesToCheck: string[] = savedCodes) {
    setIsScanning(true);
    try {
      const qs = codesToCheck.length ? `?codes=${encodeURIComponent(codesToCheck.join(","))}` : "";
      const res = await fetch(`/api/tvs${qs}`, { cache: "no-store" });
      if (res.ok) {
        const data = (await res.json()) as { tvs?: DiscoveredTv[] };
        const tvs = data.tvs ?? [];
        setDiscoveredTvs(tvs);
        // Auto-select first online same-Wi-Fi TV if none selected yet
        if (!roomCode && !localIp && tvs.length > 0) {
          const best = tvs.find((t) => t.sameWifi && t.online) ?? tvs[0];
          if (best) {
            setRoomCode(best.code);
            window.localStorage.setItem(STORAGE_REMOTE_CODE, best.code);
            setStatusMsg(`auto-connected to ${best.name} (${best.sameWifi ? "same wifi" : "other wifi"})`);
          }
        }
      }
    } catch {} finally {
      setIsScanning(false);
    }
  }

  useEffect(() => {
    void scanTvs(savedCodes);
    const timer = setInterval(() => void scanTvs(savedCodes), 8_000);
    return () => clearInterval(timer);
  }, [savedCodes.join(",")]);

  function selectTv(code: string, label?: string) {
    const clean = normalizeRoomCode(code);
    if (clean.length < 4) {
      setStatusMsg("enter a 4-digit tv code");
      return;
    }
    selectLocalTv("");
    window.localStorage.setItem(STORAGE_REMOTE_CODE, clean);
    const nextSaved = addSavedCode(clean);
    setSavedCodes(nextSaved);
    setRoomCode(clean);
    setCodeDraft("");
    setStatusMsg(`selected ${label || `tv ${clean}`}`);
    void ensureRoom({ code: clean });
    void scanTvs(nextSaved);
  }

  async function handleCast(urlOverride?: string) {
    const targetUrl = (urlOverride ?? linkInput).trim();
    if (localTv && targetUrl) {
      setIsCasting(true);
      try {
        await agent.play(targetUrl, localTv.ip, quality, lowLatency);
        const recent = [targetUrl, ...localRecent.filter((u) => u !== targetUrl)].slice(0, 12);
        setLocalRecent(recent);
        window.localStorage.setItem(STORAGE_LOCAL_RECENT, JSON.stringify(recent));
        setStatusMsg("");
        setLinkInput("");
        setView("cast");
      } catch (e) {
        setStatusMsg(e instanceof Error ? e.message : String(e));
      } finally {
        setIsCasting(false);
      }
      return;
    }
    if (localIp && !localTv) {
      setStatusMsg(agent.connected ? "that tv is off. turn it on and rescan" : "0cast isn't running on this computer");
      return;
    }
    if (!roomCode) {
      setStatusMsg("select a tv or enter its 4-digit code first");
      return;
    }
    if (!targetUrl) {
      setStatusMsg("paste a video link first");
      return;
    }
    setIsCasting(true);
    setStatusMsg(`casting to tv ${roomCode}...`);
    try {
      const res = await castLink({ code: roomCode, url: targetUrl });
      if (res && res.ok) {
        setStatusMsg(`streaming ${res.title} on tv ${roomCode}`);
        if (!urlOverride) setLinkInput("");
        setView("cast");
      } else {
        setStatusMsg(res?.error || "cast failed");
      }
    } catch (e) {
      setStatusMsg(String(e));
    } finally {
      setIsCasting(false);
    }
  }

  async function castTab(tab: string) {
    if (!localTv) {
      setStatusMsg("pick a tv this computer casts to first");
      return;
    }
    setIsCasting(true);
    try {
      await agent.playTab(tab, localTv.ip, quality, lowLatency);
      setStatusMsg("");
    } catch (e) {
      setStatusMsg(e instanceof Error ? e.message : String(e));
    } finally {
      setIsCasting(false);
    }
  }

  async function handlePaste() {
    try {
      const text = await navigator.clipboard.readText();
      if (text.trim()) {
        setLinkInput(text.trim());
        setStatusMsg("pasted link");
      }
    } catch {
      setStatusMsg("press cmd+v in the input box");
    }
  }

  const origin = typeof window !== "undefined" ? window.location.origin : "https://0cast.lakebed.app";
  const tvUrl = roomCode ? `${origin}/?tv=1&code=${roomCode}` : `${origin}/?tv=1`;
  const isPlaying = Boolean(room && room.url && room.kind !== "idle");
  const showLocal = Boolean(localIp) || (Boolean(session) && !isPlaying);
  // Players the receiver can control from here
  const canSeek = room?.kind === "video" || room?.kind === "hls";
  const canPause = canSeek || room?.kind === "youtube";
  const castError = agent.error && !session ? agent.error : "";
  const activeTvMeta = discoveredTvs.find((t) => t.code === roomCode);

  return (
    <div className="app">
      {/* LEFT RAIL */}
      <aside className="rail" aria-label="0cast navigation">
        <a
          className="rail-brand"
          href="/"
          onClick={(e) => {
            e.preventDefault();
            setView("cast");
          }}
        >
          <span className="brand-mark">0cast</span>
          <span className="rail-device">{localTv ? localTv.name : roomCode && !localIp ? `tv ${roomCode}` : "no tv"}</span>
        </a>

        <nav className="rail-nav" aria-label="pages">
          {(["cast", "recent", "tv"] as ViewKey[]).map((key) => (
            <button
              key={key}
              type="button"
              className="rail-link"
              aria-current={view === key ? "page" : undefined}
              onClick={() => setView(key)}
            >
              {key === "cast" ? "stream" : key === "recent" ? "recent" : "tv receiver"}
            </button>
          ))}
        </nav>

        <div className="rail-foot">
          <a href={tvUrl} className="btn w-full" data-variant="outline">
            open tv mode
          </a>
        </div>
      </aside>

      {/* MAIN CONTENT */}
      <main className="main">
        <div className="page">
          {view === "cast" ? (
            <>
              <div className="page-intro">
                <h1 className="page-title">stream to tv</h1>
                <p className="page-subtitle">
                  cast from this computer to a chromecast or android tv, or open this site on any tv and pair it.
                </p>
              </div>

              {/* SECTION: CAST A TAB */}
              {agent.tabs.length > 0 ? (
                <section className="settings-section">
                  <div className="settings-section-head">
                    <h2 className="settings-section-title">cast a tab</h2>
                  </div>
                  <div className="settings-group">
                    {agent.tabs.map((tab) => {
                      const followed = tab.id === agent.following;
                      return (
                        <div key={tab.id} className="settings-row" data-active={followed ? "true" : undefined}>
                          <div className="settings-row-text">
                            <div className="settings-row-title">
                              <span className="value">{tab.title || "untitled"}</span>
                            </div>
                            <div className="settings-row-desc">
                              {followed ? "the tv plays whatever this tab moves to next." : <span className="value">{tab.artist}</span>}
                            </div>
                          </div>
                          <div className="settings-row-control">
                            {followed ? (
                              <button type="button" className="btn" data-variant="destructive" onClick={() => void controlLocal({ action: "stop" })}>
                                stop
                              </button>
                            ) : (
                              <button type="button" className="btn" data-variant="default" disabled={isCasting} onClick={() => void castTab(tab.id)}>
                                cast tab
                              </button>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </section>
              ) : null}

              {/* SECTION: CAST LINK */}
              <section className="settings-section">
                <div className="settings-section-head">
                  <h2 className="settings-section-title">cast link</h2>
                  {statusMsg || castError ? <span className="status-bar">{statusMsg || castError}</span> : null}
                </div>
                <div className="settings-group">
                  <form
                    className="settings-row-stack"
                    onSubmit={(e) => {
                      e.preventDefault();
                      void handleCast();
                    }}
                  >
                    <input
                      className="mcli-input mono w-full"
                      placeholder={localTv ? "twitch channel, youtube / .m3u8 / .mp4 link, or a file path on this computer" : "https://youtube.com/watch?v=... or .mp4 / .m3u8"}
                      value={linkInput}
                      onInput={(e) => setLinkInput((e.currentTarget as HTMLInputElement).value)}
                    />
                    <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
                      <div style={{ display: "flex", gap: 8 }}>
                        <button type="button" className="btn" data-variant="outline" onClick={() => void handlePaste()}>
                          paste
                        </button>
                        <button
                          type="button"
                          className="btn"
                          data-variant="ghost"
                          onClick={() =>
                            void handleCast(
                              "https://commondatastorage.googleapis.com/gtv-videos-bucket/sample/BigBuckBunny.mp4"
                            )
                          }
                        >
                          test demo
                        </button>
                        {localTv ? (
                          <select
                            className="mcli-input"
                            aria-label="quality"
                            value={quality}
                            onChange={(e) => {
                              const next = (e.currentTarget as HTMLSelectElement).value;
                              setQuality(next);
                              window.localStorage.setItem(STORAGE_QUALITY, next);
                            }}
                          >
                            {QUALITIES.map((q) => (
                              <option key={q} value={q}>{q}</option>
                            ))}
                          </select>
                        ) : null}
                        {localTv ? (
                          <button
                            type="button"
                            className="btn"
                            data-variant={lowLatency ? "default" : "outline"}
                            aria-pressed={lowLatency}
                            title="live streams play closer to real time. goes back to normal if the tv can't keep up."
                            onClick={() => {
                              setLowLatency(!lowLatency);
                              window.localStorage.setItem(STORAGE_LOW_LATENCY, lowLatency ? "0" : "1");
                            }}
                          >
                            low latency
                          </button>
                        ) : null}
                      </div>
                      <button type="submit" className="btn" data-variant="default" disabled={isCasting}>
                        {isCasting ? "casting..." : "cast to tv"}
                      </button>
                    </div>
                  </form>
                </div>
              </section>

              {/* SECTION: TVS (SAME WI-FI AUTO-DISCOVERY + OTHER WI-FI) */}
              <section className="settings-section">
                <div className="settings-section-head">
                  <h2 className="settings-section-title">tvs</h2>
                  <button
                    type="button"
                    className="btn"
                    data-size="xs"
                    data-variant="ghost"
                    onClick={() => void rescan()}
                  >
                    {isScanning ? "scanning..." : "rescan"}
                  </button>
                </div>
                <div className="settings-group">
                  {agent.connected ? (
                    agent.tvs.length === 0 ? (
                      <div className="settings-row">
                        <div className="settings-row-text">
                          <div className="settings-row-title">
                            <span className="dot" data-tone="warn" />
                            looking for your tv
                          </div>
                          <div className="settings-row-desc">
                            turn it on and keep it on the same wifi as this computer. it shows up here by itself.
                          </div>
                        </div>
                      </div>
                    ) : (
                      agent.tvs.map((tv) => (
                        <button
                          key={tv.ip}
                          type="button"
                          className="settings-row"
                          data-active={tv.ip === localIp ? "true" : undefined}
                          onClick={() => selectLocalTv(tv.ip)}
                        >
                          <div className="settings-row-text">
                            <div className="settings-row-title">
                              <span className="dot" data-tone="ok" />
                              <span className="value">{tv.name}</span>
                              <code className="value" style={{ color: "var(--muted-foreground)" }}>{tv.ip}</code>
                            </div>
                            <div className="settings-row-desc value">{tv.model}</div>
                          </div>
                          <div className="settings-row-control">
                            <span className="badge" data-tone="ok">from this computer</span>
                            {tv.ip === localIp ? <span className="badge">selected</span> : null}
                          </div>
                        </button>
                      ))
                    )
                  ) : (
                    <div className="settings-row">
                      <div className="settings-row-text">
                        <div className="settings-row-title">cast from this computer</div>
                        <div className="settings-row-desc">
                          {agent.failed ? (
                            <>
                              can't reach 0cast. run <code className="value">0cast serve</code> in a terminal, and allow local network access if the browser asks.
                            </>
                          ) : (
                            <>
                              plays straight on your chromecast or android tv, nothing to open on the tv. needs <code className="value">0cast serve</code> running here.
                            </>
                          )}
                        </div>
                      </div>
                      <div className="settings-row-control">
                        <button type="button" className="btn" data-variant="outline" onClick={() => agent.connect()}>
                          {agent.failed ? "retry" : "connect"}
                        </button>
                      </div>
                    </div>
                  )}
                  {discoveredTvs.length === 0 ? agent.connected ? null : (
                    <div className="settings-row">
                      <div className="settings-row-text">
                        <div className="settings-row-title">no paired tv on this wifi</div>
                        <div className="settings-row-desc">
                          open <code className="value">{origin}</code> on your tv and click open tv mode — it will appear here automatically.
                        </div>
                      </div>
                    </div>
                  ) : (
                    discoveredTvs.map((tv) => {
                      const isSelected = !localIp && tv.code === roomCode;
                      return (
                        <button
                          key={tv.code}
                          type="button"
                          className="settings-row"
                          data-active={isSelected ? "true" : undefined}
                          onClick={() => selectTv(tv.code, tv.name)}
                        >
                          <div className="settings-row-text">
                            <div className="settings-row-title">
                              <span className="dot" data-tone={tv.online ? "ok" : undefined} />
                              <span>{tv.name}</span>
                              <code className="value" style={{ color: "var(--muted-foreground)" }}>{tv.code}</code>
                            </div>
                            <div className="settings-row-desc">
                              {tv.playing && tv.title
                                ? `playing: ${tv.title}`
                                : tv.online
                                  ? "online · ready to receive stream"
                                  : "offline · open tv mode to wake"}
                            </div>
                          </div>
                          <div className="settings-row-control">
                            <span className="badge" data-tone={tv.sameWifi ? "ok" : "warn"}>
                              {tv.sameWifi ? "same wifi" : "other wifi"}
                            </span>
                            {isSelected ? <span className="badge">selected</span> : null}
                          </div>
                        </button>
                      );
                    })
                  )}

                  {/* Pair a TV on another Wi-Fi by 4-digit code */}
                  <div className="settings-row">
                    <div className="settings-row-text">
                      <div className="settings-row-title">pair tv on another wifi</div>
                      <div className="settings-row-desc">
                        enter a 4-digit code from any tv anywhere to add it to your list.
                      </div>
                    </div>
                    <form
                      className="settings-row-control"
                      onSubmit={(e) => {
                        e.preventDefault();
                        selectTv(codeDraft);
                      }}
                    >
                      <input
                        className="mcli-input mono"
                        style={{ width: 110, letterSpacing: "0.14em" }}
                        placeholder="4829"
                        maxLength={6}
                        value={codeDraft}
                        onInput={(e) => setCodeDraft((e.currentTarget as HTMLInputElement).value)}
                      />
                      <button type="submit" className="btn" data-variant="outline">
                        pair
                      </button>
                    </form>
                  </div>
                </div>
              </section>

              {/* SECTION: NOW PLAYING */}
              <section className="settings-section">
                <div className="settings-section-head">
                  <h2 className="settings-section-title">playback</h2>
                  {showLocal ? (
                    session ? (
                      <span className="badge" data-tone={session.state === "PLAYING" ? "ok" : "warn"}>
                        <span className="dot" data-tone={session.state === "PLAYING" ? "ok" : "warn"} />
                        {session.state === "PLAYING" && session.is_live ? "live" : session.state}
                      </span>
                    ) : null
                  ) : isPlaying && room ? (
                    <span className="badge" data-tone={room.paused ? "warn" : "ok"}>
                      <span className="dot" data-tone={room.paused ? "warn" : "ok"} />
                      {room.paused ? "paused" : "live"}
                    </span>
                  ) : null}
                </div>
                <div className="settings-group">
                  {showLocal && session ? (
                    <>
                      <div className="settings-row">
                        <div className="settings-row-text">
                          <div className="settings-row-title">
                            <span className="value">{session.title}</span>
                          </div>
                          <div className="settings-row-desc mono">
                            <span className="value">{sessionTv}</span> · {clock(session.time)}
                            {session.low_latency ? " · low latency" : ""}
                            {session.duration ? ` / ${clock(session.duration)}` : ""}
                          </div>
                        </div>
                        <div className="settings-row-control">
                          {session.is_live ? null : (
                            <button type="button" className="btn" data-variant="outline" onClick={() => void controlLocal({ action: "seek", value: -15 })}>
                              -15s
                            </button>
                          )}
                          <button
                            type="button"
                            className="btn"
                            data-variant="default"
                            disabled={session.state === "STARTING"}
                            onClick={() => void controlLocal({ action: session.state === "PAUSED" ? "resume" : "pause" })}
                          >
                            {session.state === "PAUSED" ? "play" : "pause"}
                          </button>
                          {session.is_live ? null : (
                            <button type="button" className="btn" data-variant="outline" onClick={() => void controlLocal({ action: "seek", value: 15 })}>
                              +15s
                            </button>
                          )}
                        </div>
                      </div>
                      <div className="settings-row">
                        <div className="settings-row-text">
                          <div className="settings-row-title">volume</div>
                          <div className="settings-row-desc">keep this computer on while you watch.</div>
                        </div>
                        <div className="settings-row-control">
                          <input
                            type="range"
                            aria-label="volume"
                            min={0}
                            max={100}
                            value={Math.round((session.volume ?? 0) * 100)}
                            onChange={(e) =>
                              void controlLocal({
                                action: "volume",
                                value: Number((e.currentTarget as HTMLInputElement).value) / 100,
                              })
                            }
                          />
                          <button type="button" className="btn" data-variant="outline" onClick={() => void controlLocal({ action: "mute", value: !session.muted })}>
                            {session.muted ? "unmute" : "mute"}
                          </button>
                          <button type="button" className="btn" data-variant="destructive" onClick={() => void controlLocal({ action: "stop" })}>
                            stop
                          </button>
                        </div>
                      </div>
                    </>
                  ) : !showLocal && isPlaying && room ? (
                    <>
                      <div className="settings-row">
                        <div className="settings-row-text">
                          <div className="settings-row-title">
                            <span className="value">{room.title}</span>
                            <span className="badge">{room.kind}</span>
                          </div>
                          <div className="settings-row-desc mono value">{room.url}</div>
                        </div>
                        <div className="settings-row-control">
                          {canSeek ? (
                          <button
                            type="button"
                            className="btn"
                            data-variant="outline"
                            onClick={() => void seekRelative({ code: roomCode, delta: -15 })}
                          >
                            -15s
                          </button>
                          ) : null}
                          {canPause ? (
                          <button
                            type="button"
                            className="btn"
                            data-variant="default"
                            onClick={() => void togglePause({ code: roomCode })}
                          >
                            {room.paused ? "play" : "pause"}
                          </button>
                          ) : null}
                          {canSeek ? (
                          <button
                            type="button"
                            className="btn"
                            data-variant="outline"
                            onClick={() => void seekRelative({ code: roomCode, delta: 15 })}
                          >
                            +15s
                          </button>
                          ) : null}
                        </div>
                      </div>
                      <div className="settings-row">
                        <div className="settings-row-text">
                          <div className="settings-row-title">audio & session</div>
                          <div className="settings-row-desc">
                            casting to {activeTvMeta ? activeTvMeta.name : `tv ${roomCode}`}
                            {activeTvMeta ? ` (${activeTvMeta.sameWifi ? "same wifi" : "other wifi"})` : ""}
                          </div>
                        </div>
                        <div className="settings-row-control">
                          {canPause ? (
                          <button
                            type="button"
                            className="btn"
                            data-variant="outline"
                            onClick={() => void toggleMute({ code: roomCode })}
                          >
                            {room.muted ? "unmute" : "mute"}
                          </button>
                          ) : null}
                          <button
                            type="button"
                            className="btn"
                            data-variant="destructive"
                            onClick={() => void stopCast({ code: roomCode })}
                          >
                            stop
                          </button>
                        </div>
                      </div>
                    </>
                  ) : (
                    <div className="settings-row">
                      <div className="settings-row-text">
                        <div className="settings-row-title">nothing playing</div>
                        <div className="settings-row-desc">
                          {localTv
                            ? "paste a link above to start."
                            : roomCode && !localIp
                            ? `tv ${roomCode} is selected and idle. paste a link above to start.`
                            : "select a tv above or pair a 4-digit code to start."}
                        </div>
                      </div>
                    </div>
                  )}
                </div>
              </section>
            </>
          ) : view === "recent" ? (
            <>
              <div className="page-intro">
                <h1 className="page-title">recent casts</h1>
                <p className="page-subtitle">
                  click any link to stream it again to <span className="value">{localTv ? localTv.name : `tv ${roomCode || "—"}`}</span>.
                </p>
              </div>
              <section className="settings-section">
                <div className="settings-section-head">
                  <h2 className="settings-section-title">history</h2>
                </div>
                <div className="settings-group">
                  {localIp && localRecent.length > 0 ? (
                    localRecent.map((url) => (
                      <button key={url} type="button" className="settings-row" onClick={() => void handleCast(url)}>
                        <div className="settings-row-text">
                          <div className="settings-row-title">
                            <span className="value">{url}</span>
                          </div>
                        </div>
                      </button>
                    ))
                  ) : localIp || !history || history.length === 0 ? (
                    <div className="settings-row">
                      <div className="settings-row-text">
                        <div className="settings-row-title">no recent casts</div>
                        <div className="settings-row-desc">links you cast to this tv appear here.</div>
                      </div>
                    </div>
                  ) : (
                    history.map((item) => (
                      <button
                        key={item.id}
                        type="button"
                        className="settings-row"
                        onClick={() => void handleCast(item.url)}
                      >
                        <div className="settings-row-text">
                          <div className="settings-row-title">
                            <span className="value">{item.title}</span>
                          </div>
                          <div className="settings-row-desc mono value">{item.url}</div>
                        </div>
                        <div className="settings-row-control">
                          <span className="badge">{item.kind}</span>
                        </div>
                      </button>
                    ))
                  )}
                </div>
              </section>
            </>
          ) : (
            <>
              <div className="page-intro">
                <h1 className="page-title">tv receiver</h1>
                <p className="page-subtitle">open this link on your living room tv browser or test it in a new tab.</p>
              </div>
              <section className="settings-section">
                <div className="settings-section-head">
                  <h2 className="settings-section-title">receiver url</h2>
                </div>
                <div className="settings-group">
                  <div className="settings-row">
                    <div className="settings-row-text">
                      <div className="settings-row-title">direct tv link</div>
                      <div className="settings-row-desc mono value">{tvUrl}</div>
                    </div>
                    <div className="settings-row-control">
                      <button
                        type="button"
                        className="btn"
                        data-variant="outline"
                        onClick={() => {
                          void navigator.clipboard.writeText(tvUrl);
                          setStatusMsg("copied tv link");
                        }}
                      >
                        copy
                      </button>
                      <a href={tvUrl} target="_blank" rel="noreferrer" className="btn" data-variant="default">
                        open tv
                      </a>
                    </div>
                  </div>
                  <div className="settings-row">
                    <div className="settings-row-text">
                      <div className="settings-row-title">appearance</div>
                      <div className="settings-row-desc">switch between dark, light, or system theme.</div>
                    </div>
                    <div className="settings-row-control">
                      {(["dark", "light", "system"] as ThemeMode[]).map((m) => (
                        <button
                          key={m}
                          type="button"
                          className="btn"
                          data-size="xs"
                          data-variant={theme === m ? "default" : "outline"}
                          onClick={() => setTheme(m)}
                        >
                          {m}
                        </button>
                      ))}
                    </div>
                  </div>
                </div>
              </section>
            </>
          )}
        </div>
      </main>
    </div>
  );
}

function HomeEntry() {
  const isTv =
    typeof window !== "undefined" &&
    new URLSearchParams(window.location.search).get("tv") === "1";
  return isTv ? <TvReceiverPage /> : <RemoteCastPage />;
}

export function App() {
  return (
    <>
      <style>{MCLI_CSS}</style>
      <Router>
        <Routes>
          <Route path="/" element={<HomeEntry />} />
          <Route path="/tv" element={<TvReceiverPage />} />
          <Route path="*" element={<HomeEntry />} />
        </Routes>
      </Router>
    </>
  );
}
