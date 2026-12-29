import {
  boolean,
  capsule,
  endpoint,
  json,
  mutation,
  number,
  query,
  string,
  table,
  text,
} from "lakebed/server";
import { normalizeRoomCode, parseCastUrl } from "../shared/media";

function hashNetworkIp(rawIp: string): string {
  const clean = rawIp.split(",")[0]?.trim() || "local";
  let h = 2166136261;
  for (let i = 0; i < clean.length; i++) {
    h ^= clean.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return "net_" + (h >>> 0).toString(16).padStart(8, "0");
}

function getRequestNetId(headers: { get(name: string): string | null }): string {
  const ip =
    headers.get("cf-connecting-ip") ||
    headers.get("x-real-ip") ||
    headers.get("x-forwarded-for") ||
    "local";
  return hashNetworkIp(ip);
}

export default capsule({
  name: "0cast",

  auth: { requireSignIn: false },

  schema: {
    rooms: table({
      code: string(),
      name: string().default("living room tv"),
      netId: string().default(""),
      lastSeenAt: number().default(0),
      url: string().default(""),
      title: string().default(""),
      kind: string().default("idle"),
      embedId: string().default(""),
      paused: boolean().default(false),
      muted: boolean().default(false),
      playSeq: number().default(0),
      seekSeq: number().default(0),
      seekDelta: number().default(0),
      lastActiveAt: number().default(0),
    })
      .index("by_code", ["code"])
      .index("by_net", ["netId"]),

    history: table({
      roomCode: string(),
      url: string(),
      title: string(),
      kind: string(),
      castAt: number(),
    }).index("by_room", ["roomCode"]),
  },

  queries: {
    room: query(
      async (ctx, args: { code: string }) => {
        const code = normalizeRoomCode(args.code);
        if (!code) return null;
        return await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", code))
          .first();
      },
      {
        tool: {
          description: "Get the current playback state for a 0cast TV room code.",
          args: { code: string() },
        },
      }
    ),

    history: query(
      async (ctx, args: { code: string }) => {
        const code = normalizeRoomCode(args.code);
        if (!code) return [];
        return await ctx.db.history
          .withIndex("by_room", (q) => q.eq("roomCode", code))
          .order("desc")
          .take(12);
      },
      {
        tool: {
          description: "List recent cast links for a 0cast TV room code.",
          args: { code: string() },
        },
      }
    ),
  },

  mutations: {
    ensureRoom: mutation(
      async (ctx, args: { code: string; name?: string }) => {
        const code = normalizeRoomCode(args.code);
        if (!code) return null;
        const existing = await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", code))
          .first();
        if (existing) {
          if (args.name?.trim() && args.name.trim() !== existing.name) {
            await ctx.db.rooms.update(existing.id, { name: args.name.trim() });
          }
          return existing;
        }

        const now = Date.now();
        return await ctx.db.rooms.insert({
          code,
          name: args.name?.trim() || "living room tv",
          netId: "",
          lastSeenAt: now,
          url: "",
          title: "",
          kind: "idle",
          embedId: "",
          paused: false,
          muted: false,
          playSeq: 0,
          seekSeq: 0,
          seekDelta: 0,
          lastActiveAt: now,
        });
      },
      {
        tool: {
          description: "Create or fetch a 0cast TV room by code.",
          args: { code: string(), name: string().optional() },
        },
      }
    ),

    renameRoom: mutation(
      async (ctx, args: { code: string; name: string }) => {
        const code = normalizeRoomCode(args.code);
        const name = args.name.trim();
        if (!code || !name) return;
        const existing = await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", code))
          .first();
        if (existing) {
          await ctx.db.rooms.update(existing.id, { name });
        }
      },
      {
        tool: {
          description: "Rename a 0cast TV room.",
          args: { code: string(), name: string() },
        },
      }
    ),

    castLink: mutation(
      async (
        ctx,
        args: { code: string; url: string; title?: string }
      ): Promise<{ ok: boolean; error?: string; title?: string; kind?: string; url?: string }> => {
        const code = normalizeRoomCode(args.code);
        if (!code) return { ok: false, error: "select or pair a tv first" };

        const parsed = parseCastUrl(args.url);
        if (!parsed) return { ok: false, error: "paste a valid video link" };

        const title = args.title?.trim() || parsed.title;
        const now = Date.now();

        const existing = await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", code))
          .first();

        if (existing) {
          await ctx.db.rooms.update(existing.id, {
            url: parsed.url,
            title,
            kind: parsed.kind,
            embedId: parsed.embedId,
            paused: false,
            playSeq: existing.playSeq + 1,
            lastActiveAt: now,
          });
        } else {
          await ctx.db.rooms.insert({
            code,
            name: "living room tv",
            netId: "",
            lastSeenAt: 0,
            url: parsed.url,
            title,
            kind: parsed.kind,
            embedId: parsed.embedId,
            paused: false,
            muted: false,
            playSeq: 1,
            seekSeq: 0,
            seekDelta: 0,
            lastActiveAt: now,
          });
        }

        await ctx.db.history.insert({
          roomCode: code,
          url: parsed.url,
          title,
          kind: parsed.kind,
          castAt: now,
        });

        return { ok: true, title, kind: parsed.kind, url: parsed.url };
      },
      {
        tool: {
          description: "Cast a video link (YouTube, Twitch, Vimeo, MP4, HLS) to a TV room.",
          args: { code: string(), url: string(), title: string().optional() },
        },
      }
    ),

    togglePause: mutation(
      async (ctx, args: { code: string }) => {
        const code = normalizeRoomCode(args.code);
        const room = await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", code))
          .first();
        if (!room) return;
        await ctx.db.rooms.update(room.id, {
          paused: !room.paused,
          lastActiveAt: Date.now(),
        });
      },
      {
        tool: {
          description: "Toggle pause/play on the TV room.",
          args: { code: string() },
        },
      }
    ),

    toggleMute: mutation(
      async (ctx, args: { code: string }) => {
        const code = normalizeRoomCode(args.code);
        const room = await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", code))
          .first();
        if (!room) return;
        await ctx.db.rooms.update(room.id, {
          muted: !room.muted,
          lastActiveAt: Date.now(),
        });
      },
      {
        tool: {
          description: "Toggle mute on the TV room.",
          args: { code: string() },
        },
      }
    ),

    seekRelative: mutation(
      async (ctx, args: { code: string; delta: number }) => {
        const code = normalizeRoomCode(args.code);
        const room = await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", code))
          .first();
        if (!room) return;
        await ctx.db.rooms.update(room.id, {
          seekSeq: room.seekSeq + 1,
          seekDelta: args.delta,
          lastActiveAt: Date.now(),
        });
      },
      {
        tool: {
          description: "Seek forward or backward by delta seconds on the TV room.",
          args: { code: string(), delta: number() },
        },
      }
    ),

    stopCast: mutation(
      async (ctx, args: { code: string }) => {
        const code = normalizeRoomCode(args.code);
        const room = await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", code))
          .first();
        if (!room) return;
        await ctx.db.rooms.update(room.id, {
          url: "",
          title: "",
          kind: "idle",
          embedId: "",
          paused: false,
          lastActiveAt: Date.now(),
        });
      },
      {
        tool: {
          description: "Stop casting and return the TV to standby.",
          args: { code: string() },
        },
      }
    ),
  },

  endpoints: {
    health: endpoint({ method: "GET", path: "/api/health" }, () => text("ok")),

    // TV sends heartbeat so server knows its Wi-Fi network fingerprint + online status
    tvHeartbeat: endpoint({ method: "POST", path: "/api/tv/heartbeat" }, async (ctx, req) => {
      const netId = getRequestNetId(req.headers);
      let body: { code?: string; name?: string } = {};
      try {
        body = (await req.json()) as { code?: string; name?: string };
      } catch {
        return json({ ok: false, error: "invalid json" }, { status: 400 });
      }
      const code = normalizeRoomCode(body.code ?? "");
      if (!code) return json({ ok: false, error: "missing code" }, { status: 400 });

      const now = Date.now();
      const existing = await ctx.db.rooms
        .withIndex("by_code", (q) => q.eq("code", code))
        .first();

      if (existing) {
        await ctx.db.rooms.update(existing.id, {
          netId,
          lastSeenAt: now,
          ...(body.name?.trim() ? { name: body.name.trim() } : {}),
        });
      } else {
        await ctx.db.rooms.insert({
          code,
          name: body.name?.trim() || "living room tv",
          netId,
          lastSeenAt: now,
          url: "",
          title: "",
          kind: "idle",
          embedId: "",
          paused: false,
          muted: false,
          playSeq: 0,
          seekSeq: 0,
          seekDelta: 0,
          lastActiveAt: now,
        });
      }
      return json({ ok: true, code, netId });
    }),

    // Remote discovers TVs on the SAME Wi-Fi automatically + checks status of saved/remote TVs
    discoverTvs: endpoint({ method: "GET", path: "/api/tvs" }, async (ctx, req) => {
      const callerNetId = getRequestNetId(req.headers);
      const now = Date.now();
      const ONLINE_WINDOW_MS = 45_000;

      // 1. All TVs currently on the exact same Wi-Fi network
      const sameNetRooms = await ctx.db.rooms
        .withIndex("by_net", (q) => q.eq("netId", callerNetId))
        .take(20);

      // 2. Any saved/remote TV codes passed via ?codes=4829,1234
      const rawCodes = req.query.get("codes") ?? "";
      const extraCodes = rawCodes
        .split(",")
        .map((c) => normalizeRoomCode(c))
        .filter((c) => c.length >= 4);

      const byCode = new Map<
        string,
        {
          code: string;
          name: string;
          sameWifi: boolean;
          online: boolean;
          playing: boolean;
          title: string;
          kind: string;
          lastSeenAt: number;
        }
      >();

      for (const r of sameNetRooms) {
        const online = now - r.lastSeenAt <= ONLINE_WINDOW_MS;
        if (!online && !extraCodes.includes(r.code)) continue;
        byCode.set(r.code, {
          code: r.code,
          name: r.name,
          sameWifi: true,
          online,
          playing: Boolean(r.url && r.kind !== "idle"),
          title: r.title,
          kind: r.kind,
          lastSeenAt: r.lastSeenAt,
        });
      }

      for (const c of extraCodes) {
        if (byCode.has(c)) continue;
        const r = await ctx.db.rooms
          .withIndex("by_code", (q) => q.eq("code", c))
          .first();
        if (r) {
          byCode.set(r.code, {
            code: r.code,
            name: r.name,
            sameWifi: r.netId !== "" && r.netId === callerNetId,
            online: now - r.lastSeenAt <= ONLINE_WINDOW_MS,
            playing: Boolean(r.url && r.kind !== "idle"),
            title: r.title,
            kind: r.kind,
            lastSeenAt: r.lastSeenAt,
          });
        }
      }

      const tvs = Array.from(byCode.values()).sort((a, b) => {
        if (a.sameWifi !== b.sameWifi) return a.sameWifi ? -1 : 1;
        if (a.online !== b.online) return a.online ? -1 : 1;
        return b.lastSeenAt - a.lastSeenAt;
      });

      return json({ netId: callerNetId, tvs });
    }),
  },
});
