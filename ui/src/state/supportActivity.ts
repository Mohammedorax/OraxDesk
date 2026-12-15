import { isProtocolKind, type ProtocolKind } from "../lib/types";

export interface SessionIdentity {
  sessionId: string;
  profileId: string | null;
  address: string;
  port: number;
  protocol?: ProtocolKind;
  state?: string | null;
  elapsedS?: number;
}

export type SupportEvent =
  | ({ type: "started" | "host-adopted" } & SessionIdentity)
  | { type: "state"; sessionId: string; state: string; failed?: boolean }
  | { type: "route"; sessionId: string; route: "direct" | "relay" | "unknown" }
  | { type: "ended"; sessionId: string; durationS?: number };

export interface SupportSession {
  sessionId: string;
  profileId: string | null;
  protocol: ProtocolKind | null;
  state: string;
  startedAt: number | null;
  connectedAt: number | null;
  endedAt: number | null;
  durationS: number | null;
  route: "direct" | "relay" | null;
  established: boolean;
  failed: boolean;
}

export interface SupportActivityData {
  live: SupportSession[];
  recent: SupportSession[];
}

export const emptyActivity: SupportActivityData = { live: [], recent: [] };
const states = new Set(["idle", "resolving", "connecting", "authenticating", "negotiating",
  "connected", "reconnecting", "disconnected"]);

function seconds(n?: number): number | null {
  return typeof n === "number" && Number.isSafeInteger(n) && n >= 0 ? n : null;
}

function session(row: SessionIdentity, startedAt: number | null, state: string): SupportSession {
  return {
    sessionId: row.sessionId,
    profileId: typeof row.profileId === "string" ? row.profileId : null,
    protocol: isProtocolKind(row.protocol) ? row.protocol : null,
    state, startedAt, connectedAt: null, endedAt: null, durationS: null, route: null,
    established: state === "connected", failed: false,
  };
}

// Never infer a successful handshake or its precise time from a window opening.
export function seedActivity(data: SupportActivityData, rows: SessionIdentity[], now: number) {
  const seen = new Set([...data.live, ...data.recent].map(s => s.sessionId));
  const added: SupportSession[] = [];
  for (const row of rows) {
    if (!row || typeof row.sessionId !== "string" || !row.sessionId || seen.has(row.sessionId)) continue;
    seen.add(row.sessionId);
    const elapsed = seconds(row.elapsedS);
    added.push(session(row, elapsed !== null && elapsed * 1000 <= now ? now - elapsed * 1000 : null,
      row.state && states.has(row.state) ? row.state : "open"));
  }
  return added.length ? { ...data, live: [...data.live, ...added] } : data;
}

/** Driven exclusively by the existing lifecycle subscription, never stats or frames. */
export function observe(data: SupportActivityData, event: SupportEvent, now: number): SupportActivityData {
  const current = data.live.find(s => s.sessionId === event.sessionId);
  if (event.type === "started" && !current) {
    return { ...data, live: [session(event, now, "connecting"), ...data.live] };
  }
  if (!current) return data;
  let next: SupportSession;
  switch (event.type) {
    case "host-adopted":
      if (typeof event.profileId !== "string" || !event.profileId) return data;
      next = { ...current, profileId: event.profileId };
      break;
    case "route":
      next = { ...current, route: event.route === "direct" || event.route === "relay" ? event.route : null };
      break;
    case "state": {
      if (!states.has(event.state)) return data;
      const connected = event.state === "connected";
      next = {
        ...current, state: event.state, established: current.established || connected,
        connectedAt: connected && !current.established ? now : current.connectedAt,
        route: event.state === "reconnecting" ? null : current.route,
        failed: event.state === "disconnected" && event.failed === true,
      };
      break;
    }
    case "ended": {
      const interrupted = current.failed || current.state === "reconnecting";
      const state = current.established ? (interrupted ? "interrupted" : "established")
        : current.failed ? "failed" : "ended";
      const ended = { ...current, state, endedAt: now, durationS: seconds(event.durationS) };
      return { live: data.live.filter(s => s !== current), recent: [ended, ...data.recent.slice(0, 99)] };
    }
    default: return data;
  }
  return { ...data, live: data.live.map(s => s === current ? next : s) };
}
