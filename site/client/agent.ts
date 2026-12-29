import { useEffect, useRef, useState } from "preact/hooks";

// `0cast serve` on this computer. Browsers let an https page call 127.0.0.1 over http.
const AGENT_URL = "http://127.0.0.1:8786";
const STORAGE_AGENT = "0cast_agent";

export interface AgentTv {
  ip: string;
  name: string;
  model: string;
}

export interface AgentSession {
  source: string;
  title: string;
  tv: string;
  state: string;
  is_live: boolean;
  low_latency?: boolean;
  time: number;
  duration: number | null;
  volume: number | null;
  muted: boolean;
}

/** A tab in this computer's browser with something playing or paused in it */
export interface AgentTab {
  id: string;
  title: string;
  artist: string;
}

interface AgentState {
  version: string;
  tvs: AgentTv[];
  session: AgentSession | null;
  error: string | null;
  /** The tab the TV is keeping up with */
  following?: string | null;
}

export type AgentCommand =
  | { action: "pause" | "resume" | "stop" }
  | { action: "seek" | "volume"; value: number }
  | { action: "mute"; value: boolean };

async function request<T = AgentState>(path: string, body?: unknown): Promise<T | null> {
  const res = await fetch(AGENT_URL + path, {
    method: path === "/api/state" || path === "/api/tabs" ? "GET" : "POST",
    headers: body ? { "Content-Type": "application/json" } : undefined,
    body: body ? JSON.stringify(body) : undefined,
    cache: "no-store",
  });
  const text = await res.text();
  if (!res.ok) {
    let message = `0cast answered ${res.status}`;
    try {
      message = (JSON.parse(text) as { error?: string }).error || message;
    } catch {}
    throw new Error(message);
  }
  return text ? (JSON.parse(text) as T) : null;
}

export function useAgent() {
  // Polls only once a call has worked. Until then every call can make the browser ask for
  // permission, so it takes a click.
  const [enabled, setEnabled] = useState(() => window.localStorage.getItem(STORAGE_AGENT) === "1");
  const [state, setState] = useState<AgentState | null>(null);
  const [tabs, setTabs] = useState<AgentTab[]>([]);
  const [failed, setFailed] = useState(false);
  const lastScan = useRef(0);

  async function refresh() {
    try {
      let next = await request("/api/state");
      // A TV that was off shows up by itself once it's on.
      if (next && next.tvs.length === 0 && Date.now() - lastScan.current > 15_000) {
        lastScan.current = Date.now();
        next = await request("/api/scan");
      }
      setState(next);
      setFailed(false);
      window.localStorage.setItem(STORAGE_AGENT, "1");
      setEnabled(true);
    } catch {
      setState(null);
      setFailed(true);
      return;
    }
    if (document.hidden) return;
    // An older `0cast serve` doesn't know about tabs.
    const found = await request<{ tabs: AgentTab[] }>("/api/tabs").catch(() => null);
    setTabs(found?.tabs ?? []);
  }

  const delay = state ? 2_000 : 6_000;
  useEffect(() => {
    if (!enabled) return;
    let timer = 0;
    let stopped = false;
    async function loop() {
      await refresh();
      if (!stopped) timer = window.setTimeout(() => void loop(), delay);
    }
    void loop();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [enabled, delay]);

  return {
    connected: state !== null,
    failed,
    tvs: state?.tvs ?? [],
    session: state?.session ?? null,
    error: state?.error ?? null,
    tabs: state ? tabs : [],
    following: state?.following ?? null,
    connect: () => void refresh(),
    async scan() {
      setState(await request("/api/scan"));
    },
    async play(source: string, tv: string, quality: string, lowLatency: boolean) {
      await request("/api/play", { source, tv, quality, low_latency: lowLatency });
      await refresh();
    },
    async playTab(tab: string, tv: string, quality: string, lowLatency: boolean) {
      await request("/api/play", { tab, tv, quality, low_latency: lowLatency });
      await refresh();
    },
    async control(command: AgentCommand) {
      await request("/api/control", command);
      await refresh();
    },
  };
}
