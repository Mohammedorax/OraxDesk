import type { FilesEventPayload } from "../lib/tauri";

export type TransferSignal = Pick<FilesEventPayload, "sessionId" | "id" | "type">;
export interface TransferMark {
  id: string;
  sessionId: string;
  failedUntil: number | null;
}

/** Only lifecycle signals. Transfer names, paths, credentials and raw errors
 * never enter the summary. Ignore progress rather than redraw per chunk. */
export function trackTransfer(rows: TransferMark[], event: TransferSignal, now: number): TransferMark[] {
  const { id, sessionId, type } = event;
  if (!id || !sessionId || typeof id !== "string" || typeof sessionId !== "string") return rows;
  const failure = type === "failed" || type === "destination-conflict" || type === "interrupted";
  const start = type === "started" || type === "restarted";
  if (!failure && !start && type !== "completed" && type !== "cancelled") return rows;
  const previous = rows.find(r => r.id === id && r.sessionId === sessionId);
  if (!previous && !failure && !start) return rows;
  if (previous && start && previous.failedUntil === null) return rows;
  const rest = previous ? rows.filter(r => r !== previous) : rows;
  if (!failure && !start) return rest;
  return [{ id, sessionId, failedUntil: failure ? now + 30000 : null }, ...rest.slice(0, 511)];
}
