import { inTauri, mustInvoke } from "./tauri";

const DAY = 24 * 60 * 60 * 1000;
export const UPDATE_RETRY_MS = 5 * 60 * 1000;
const LAST_SUCCESS = "deskvnc.update-check.v1";
const LAST_FAILURE = "deskvnc.update-check-failure.v1";
let checkedAt = 0;
let failedAt = 0;

function getTimestamp(key: string): number {
  try { return Number(localStorage.getItem(key)); } catch { return 0; }
}

function saveTimestamp(key: string, time: number): void {
  try { localStorage.setItem(key, String(time)); } catch { /* in-memory fallback */ }
}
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
  pending = mustInvoke<string | null>("check_latest_release").then((version) => {
    checkedAt = Date.now();
    failedAt = 0;
    saveTimestamp(LAST_SUCCESS, checkedAt);
    saveTimestamp(LAST_FAILURE, 0);
    return version;
  }, (error: unknown) => {
    failedAt = Date.now();
    saveTimestamp(LAST_FAILURE, failedAt);
    throw error;
  }).finally(() => { pending = null; });
  return pending;
}

export async function checkDailyUpdate(): Promise<string | null> {
  if (!canCheckUpdates() || pending) return null;
  const now = Date.now();
  if (!updateCheckDue(now, checkedAt) || !updateCheckDue(now, getTimestamp(LAST_SUCCESS))) return null;
  const failure = Math.max(failedAt, getTimestamp(LAST_FAILURE) || 0);
  if (failure > 0 && failure <= now && now - failure < UPDATE_RETRY_MS) return null;
  return checkForUpdate();
}
