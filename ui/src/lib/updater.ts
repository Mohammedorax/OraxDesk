import { check } from "@tauri-apps/plugin-updater";
import { inTauri } from "./tauri";

const DAY = 24 * 60 * 60 * 1000;
const LAST_ATTEMPT = "deskvnc.update-check.v1";
let checkedAt = 0;

export function updateCheckDue(now: number, previous: number): boolean {
  return !Number.isFinite(previous) || previous <= 0 || previous > now || now - previous >= DAY;
}

export async function checkDailyUpdate(): Promise<string | null> {
  if (!inTauri() || ["localhost", "127.0.0.1", "[::1]"].includes(window.location.hostname)) return null;
  const now = Date.now();
  let stored = 0;
  try { stored = Number(localStorage.getItem(LAST_ATTEMPT)); } catch { /* in-memory fallback */ }
  if (!updateCheckDue(now, checkedAt) || !updateCheckDue(now, stored)) return null;
  checkedAt = now;
  try { localStorage.setItem(LAST_ATTEMPT, String(now)); } catch { /* in-memory fallback */ }
  const update = await check({ timeout: 15_000 });
  if (!update) return null;
  const version = update.version;
  await update.close().catch(() => undefined);
  return version;
}
