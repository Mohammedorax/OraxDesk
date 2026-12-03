const TTL_MS = 30 * 60 * 1000;
const LIMIT = 64;
const ID = /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i;

export interface TransferRecovery {
  id: string;
  resumeId: string;
  direction: "upload" | "download";
  path: string;
  dir: string;
  destinationName?: string;
  savedAt: number;
}

export function canAutoResume(
  interrupted: boolean,
  priorGeneration: number,
  generation: number,
  alreadyAttempted: number | undefined,
  busy: boolean,
  samePeer: boolean,
): boolean {
  return interrupted && samePeer && !busy && priorGeneration < generation && alreadyAttempted !== generation;
}

export function recoveryKey(profile: string | null, authenticatedPeer: string): string {
  if (profile === null) return "deskvnc.transfer-recovery.quick.v1." + encodeURIComponent(authenticatedPeer);
  return `deskvnc.transfer-recovery.v1.${encodeURIComponent(profile)}.${encodeURIComponent(authenticatedPeer)}`;
}

export function readRecovery(key: string, now = Date.now()): TransferRecovery[] {
  try {
    const raw = localStorage.getItem(key);
    if (!raw || raw.length > 1024 * 1024) return [];
    const rows: unknown = JSON.parse(raw);
    if (!Array.isArray(rows)) return [];
    return rows.filter((row): row is TransferRecovery =>
      row !== null && typeof row === "object"
      && typeof row.id === "string" && ID.test(row.id)
      && typeof row.resumeId === "string" && ID.test(row.resumeId)
      && (row.direction === "upload" || row.direction === "download")
      && typeof row.path === "string" && row.path.length > 0 && row.path.length <= 32768
      && typeof row.dir === "string" && row.dir.length > 0 && row.dir.length <= 32768
      && (row.destinationName === undefined || (typeof row.destinationName === "string" && row.destinationName.length > 0
        && row.destinationName.length <= 255 && !/[/\\]/.test(row.destinationName)))
      && Number.isFinite(row.savedAt) && row.savedAt <= now && now - row.savedAt < TTL_MS
    ).slice(0, LIMIT);
  } catch {
    return [];
  }
}

export function updateRecovery(key: string, removeId: string | undefined, add?: TransferRecovery): void {
  try {
    const rows = readRecovery(key).filter((row) => row.id !== removeId && row.id !== add?.id);
    if (add) rows.unshift(add);
    if (rows.length) localStorage.setItem(key, JSON.stringify(rows.slice(0, LIMIT)));
    else localStorage.removeItem(key);
  } catch {
    // The in-memory queue still works if storage is unavailable.
  }
}
