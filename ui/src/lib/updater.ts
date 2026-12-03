import { inTauri, mustInvoke } from "./tauri";

const DAY = 24 * 60 * 60 * 1000;
const LAST_ATTEMPT = "deskvnc.update-check.v1";
let checkedAt = 0;
let pending: Promise<string | null> | null = null;

export function updateCheckDue(now: number, previous: number): boolean {
  return !Number.isFinite(previous) || previous <= 0 || previous > now || now - previous >= DAY;
}

export function canCheckUpdates(): boolean {
  if (!inTauri()) return false;
  const { protocol, hostname } = window.location;
  return (protocol === "tauri:" && hostname === "localhost") ||
    ((protocol === "http:" || protocol === "https:") && hostname === "tauri.localhost");
}

export function checkForUpdate(): Promise<string | null> {
  if (!canCheckUpdates()) return Promise.resolve(null);
  if (pending) return pending;
  checkedAt = Date.now();
  try { localStorage.setItem(LAST_ATTEMPT, String(checkedAt)); } catch { /* in-memory fallback */ }
  pending = mustInvoke<string | null>("check_latest_release").finally(() => { pending = null; });
  return pending;
}

export async function checkDailyUpdate(): Promise<string | null> {
  if (!canCheckUpdates() || pending) return null;
  const now = Date.now();
  let stored = 0;
  try { stored = Number(localStorage.getItem(LAST_ATTEMPT)); } catch { /* in-memory fallback */ }
  if (!updateCheckDue(now, checkedAt) || !updateCheckDue(now, stored)) return null;
  return checkForUpdate();
}
