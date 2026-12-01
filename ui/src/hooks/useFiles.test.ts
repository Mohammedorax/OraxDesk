import { expect, it } from "vitest";
import { applyEvent, isActiveTransfer, recordQueuedTransfers } from "./useFiles";

it("shows queued files immediately and lets them settle before starting", () => {
  const queued = recordQueuedTransfers([], ["file"], ["C:/share/report.txt"], "upload");
  expect(queued[0]).toMatchObject({ name: "report.txt", state: "queued" });
  expect(isActiveTransfer(queued[0])).toBe(true);
  const cancelled = applyEvent(queued, { sessionId: "session", type: "cancelled", id: "file" });
  expect(cancelled[0].state).toBe("cancelled");
  expect(isActiveTransfer(cancelled[0])).toBe(false);
});

it("retains an early failure when the backend returns the accepted transfer IDs", () => {
  const failed = applyEvent([], { sessionId: "session", type: "failed", id: "file", error: "Access denied" });
  const rows = recordQueuedTransfers(failed, ["file"], ["/share/report.txt"], "download");
  expect(rows[0]).toMatchObject({
    name: "report.txt", direction: "download", state: "failed", error: "Access denied",
  });
});

it("retains running progress when acknowledgement arrives after events", () => {
  const started = applyEvent([], { sessionId: "session", type: "started", id: "file", name: "Report", total: 200, direction: "upload" });
  const progress = applyEvent(started, { sessionId: "session", type: "progress", id: "file", total: 200, transferred: 80, bytesPerSec: 10 });
  const rows = recordQueuedTransfers(progress, ["file"], ["report.txt"], "upload");
  expect(rows[0]).toMatchObject({ name: "Report", state: "running", transferred: 80 });
});

it("retains checkpoint status through download start, progress, and interruption", () => {
  const key = { sessionId: "session", id: "file" };
  const checkpoint = applyEvent([], { ...key, type: "checkpoint", available: false });
  const started = applyEvent(checkpoint, { ...key, type: "started", name: "Report", total: 200, direction: "download" });
  const progress = applyEvent(started, { ...key, type: "progress", total: 200, transferred: 80, bytesPerSec: 10 });
  const interrupted = applyEvent(progress, { ...key, type: "interrupted", error: "Connection lost" });
  expect(interrupted[0]).toMatchObject({
    state: "interrupted", direction: "download", transferred: 80, checkpointAvailable: false,
  });
});

it("keeps the actual destination name when a download conflicts before it starts", () => {
  const conflicted = applyEvent([], {
    sessionId: "session", type: "destination-conflict", id: "file", name: "report (1).pdf", direction: "download",
  });
  const [row] = recordQueuedTransfers(conflicted, ["file"], ["/remote/report.pdf"], "download");
  expect(row).toMatchObject({ name: "report (1).pdf", state: "failed", destinationConflict: true });
  expect(isActiveTransfer(row)).toBe(false);
});

it("keeps an upload conflict associated with the upload direction and alternate name", () => {
  const rows = applyEvent([], {
    sessionId: "session", type: "destination-conflict", id: "file", name: "report (2).pdf", direction: "upload",
  });
  expect(rows[0]).toMatchObject({ name: "report (2).pdf", direction: "upload", destinationConflict: true });
});
