import { inTauri, mustInvoke } from "./tauri";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";

const DAY = 24 * 60 * 60 * 1000;
const LAST_SUCCESS = "deskvnc.update-check.v1";
let retryAt = 0;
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
  pending = mustInvoke<string | null>("check_latest_release").then(version => {
    retryAt = 0;
    checkedAt = Date.now();
    try { localStorage.setItem(LAST_SUCCESS, String(checkedAt)); } catch { /* in-memory fallback */ }
    return version;
  }, error => {
    retryAt = Date.now() + 300_000;
    throw error;
  }).finally(() => { pending = null; });
  return pending;
}

export async function checkDailyUpdate(): Promise<string | null> {
  if (!canCheckUpdates() || pending) return null;
  const now = Date.now();
  let stored = 0;
  if (retryAt > now && retryAt - now <= 300_000) return null;
  try { stored = Number(localStorage.getItem(LAST_SUCCESS)); } catch { /* in-memory fallback */ }
  if (!updateCheckDue(now, checkedAt) || !updateCheckDue(now, stored)) return null;
  return checkForUpdate();
}

// Only the main packaged webview has updater permissions. Tauri verifies the
// signature and signed version before exposing the downloaded package.
let ready: Update | undefined;
let download: Promise<boolean> | undefined;
let installing = false;

export async function prepareUpdate(version: string): Promise<boolean> {
  if (!canCheckUpdates() || !/^\d+\.\d+\.\d+$/.test(version)) return false;
  if (ready?.version === version) return true;
  if (installing) return false;
  if (download) {
    await download;
    return ready?.version === version;
  }
  download = (async () => {
    let candidate: Update | null = null;
    try {
      candidate = await check({ timeout: 15000 });
      if (!candidate || candidate.version !== version) return false;
      await candidate.download(undefined, { timeout: 180000 });
      await ready?.close();
      ready = candidate;
      candidate = null;
      return true;
    } catch {
      return false;
    } finally {
      await candidate?.close().catch(() => {});
    }
  })().finally(() => { download = undefined; });
  return download;
}

export async function installPreparedUpdate(version: string, confirmText: string) {
  if (installing || download || !ready || ready.version !== version || !canCheckUpdates()) return "busy";
  installing = true;
  try {
    if (!window.confirm(confirmText)) return "cancelled";
    const active = await mustInvoke<unknown[]>("list_active_sessions");
    if (!Array.isArray(active) || active.length) return "sessions";
    await ready.install();
    ready = undefined;
    // The Windows installer exits the process itself. Unix installers return.
    if (!navigator.userAgent.includes("Windows NT")) {
      try { await relaunch(); } catch { return "restart"; }
    }
    return "installed";
  } catch {
    return "failed";
  } finally {
    installing = false;
  }
}
