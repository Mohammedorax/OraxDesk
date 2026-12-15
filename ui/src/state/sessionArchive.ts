import { isProtocolKind } from "../lib/types";
import type { SupportSession } from "./supportActivity";

const KEY = "oraxdesk.saved-session-ends.v1";
const RETENTION = 30 * 86400_000;
const LIMIT = 100;
const uuid = /^[a-f\d]{8}-(?:[a-f\d]{4}-){3}[a-f\d]{12}$/i;
const outcomes = new Set(["established", "failed", "interrupted", "ended"]);

function validNumber(n: unknown): n is number {
  return typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
}

// Both directions use the same allowlist. Never write one-time connections,
// hostnames, addresses, transport errors, credentials or user-supplied labels.
export function archiveRows(input: unknown, now: number): SupportSession[] {
  if (!Array.isArray(input)) return [];
  const rows: SupportSession[] = [];
  const seen = new Set<string>();
  for (const item of input) {
    if (!item || typeof item !== "object") continue;
    const { sessionId, profileId, protocol, state, startedAt, connectedAt, endedAt, durationS, route } = item;
    if (typeof sessionId !== "string" || !uuid.test(sessionId) ||
        typeof profileId !== "string" || !uuid.test(profileId) ||
        !isProtocolKind(protocol) || !outcomes.has(state) ||
        !validNumber(endedAt) || endedAt > now || endedAt <= now - RETENTION ||
        !(startedAt === null || validNumber(startedAt) && startedAt <= endedAt) ||
        !(connectedAt === null || validNumber(connectedAt) && connectedAt <= endedAt) ||
        !(durationS === null || validNumber(durationS) && durationS <= now / 1000)) continue;
    const key = sessionId + "/" + endedAt;
    if (seen.has(key)) continue;
    seen.add(key);
    rows.push({
      sessionId, profileId, protocol, state, startedAt, connectedAt, endedAt, durationS,
      established: state === "established" || state === "interrupted", failed: state === "failed",
      route: route === "direct" || route === "relay" ? route : null,
    });
    if (rows.length === LIMIT) break;
  }
  return rows;
}

export function readArchive(): SupportSession[] {
  try {
    const raw = localStorage.getItem(KEY);
    if (!raw || raw.length > 65536) return [];
    return archiveRows(JSON.parse(raw), Date.now());
  } catch { return []; }
}

export function saveArchive(recent: SupportSession[]) {
  try {
    const records = archiveRows(recent, Date.now());
    if (records.length) localStorage.setItem(KEY, JSON.stringify(records));
    else localStorage.removeItem(KEY);
    return true;
  } catch { return false; }
}

/** Reconcile only exact overlaps with the legacy second-resolution table.
 * Each observed session can account for at most one stored record. */
export function combineHistory(recent: SupportSession[], stored: SupportSession[]) {
  const matches = new Map<string, number>();
  const key = (s: SupportSession) =>
    s.profileId && s.protocol && s.connectedAt !== null && s.durationS !== null
      ? [s.profileId, s.protocol, Math.floor(s.connectedAt / 1000), s.durationS].join("/")
      : null;
  for (const s of recent) {
    const k = key(s);
    if (k && s.established) matches.set(k, (matches.get(k) ?? 0) + 1);
  }
  const items = [...recent];
  for (const s of stored) {
    const k = key(s);
    if (k && matches.get(k)) matches.set(k, matches.get(k)! - 1);
    else items.push(s);
  }
  return items.sort((a, b) => (b.endedAt ?? b.connectedAt ?? 0) - (a.endedAt ?? a.connectedAt ?? 0));
}
