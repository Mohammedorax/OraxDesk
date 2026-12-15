// Use a monotonic clock and never persist identifiers or addresses.
export interface DialTiming { start: number; resolved: number; attemptId: string }
const pending = new Map<string, DialTiming>();
function prune(now: number): void {
  for (const [id, d] of pending) if (now - d.resolved >= 15000) pending.delete(id);
}
export function markSupportDial(id: string, start: number): void {
  const resolved = performance.now();
  prune(resolved);
  pending.delete(id);
  if (pending.size >= 32) pending.delete(pending.keys().next().value!);
  pending.set(id, { start, resolved, attemptId: crypto.randomUUID() });
}
export function supportTiming(id?: string | null): DialTiming | undefined {
  if (!id) return;
  const dial = pending.get(id);
  return dial && performance.now() - dial.resolved < 15000 ? dial : undefined;
}
export function clearSupportDial(id: string, dial: DialTiming): void {
  if (pending.get(id) === dial) pending.delete(id);
}
