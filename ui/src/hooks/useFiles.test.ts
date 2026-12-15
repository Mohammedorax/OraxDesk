import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { listenFiles } from "../lib/tauri";
import { applyEvent, isActiveTransfer, recordQueuedTransfers, useFiles, type FilesApi } from "./useFiles";

const clipboardTransfer = vi.hoisted(() => ({
  paths: vi.fn<() => Promise<string[]>>(),
  upload: vi.fn(async () => ["clipboard-upload"]),
}));

vi.mock("../lib/tauri", async (original) => ({
  ...(await original<typeof import("../lib/tauri")>()),
  filesConnect: vi.fn(async () => ({ status: "connected", host: "test-peer", username: "", home: "/home" })),
  filesList: vi.fn(async () => []),
  filesClipboardPaths: clipboardTransfer.paths,
  filesUpload: clipboardTransfer.upload,
  listenFiles: vi.fn(async () => () => {}),
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it("flushes the latest concurrent snapshots before interruption without reopening a settled row", async () => {
  vi.useFakeTimers();
  const root = createRoot(document.createElement("div"));
  let files!: FilesApi;
  let emit!: Parameters<typeof listenFiles>[0];
  vi.mocked(listenFiles).mockImplementationOnce(async handler => {
    emit = handler;
    return () => {};
  });
  function Probe() {
    files = useFiles("batch", false, true);
    return null;
  }
  try {
    await act(async () => root.render(createElement(Probe)));
    const base = { sessionId: "batch", total: 100, direction: "download" as const };
    act(() => {
      for (const id of ["a", "b"]) emit({ ...base, type: "started", id, name: id });
    });
    act(() => {
      for (const id of ["a", "b"]) for (let i = 1; i <= 80; i++) {
        emit({ ...base, type: "progress", id, transferred: i, bytesPerSec: 10 });
      }
    });
    expect(files.transfers.every(row => row.transferred === 0)).toBe(true);
    act(() => emit({ sessionId: "batch", id: "a", type: "interrupted", error: "offline" }));
    expect(files.transfers.find(row => row.id === "a")).toMatchObject({ state: "interrupted", transferred: 80 });
    expect(files.transfers.find(row => row.id === "b")).toMatchObject({ state: "running", transferred: 80 });
    act(() => {
      emit({ ...base, type: "progress", id: "a", transferred: 90, bytesPerSec: 10 });
      emit({ sessionId: "batch", id: "b", type: "completed" });
      vi.advanceTimersByTime(64);
    });
    expect(files.transfers.find(row => row.id === "a")?.state).toBe("interrupted");
    expect(files.transfers.find(row => row.id === "b")?.state).toBe("completed");
  } finally {
    act(() => root.unmount());
    vi.useRealTimers();
  }
});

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

it("queues copied files for the chosen directory and discards a clipboard read from a previous connection", async () => {
  const root = createRoot(document.createElement("div"));
  let files!: FilesApi;
  function Harness() {
    files = useFiles("clipboard-session", false, true);
    return null;
  }
  clipboardTransfer.upload.mockClear();
  clipboardTransfer.paths.mockResolvedValueOnce(["C:/home/copied.txt"]);
  try {
    await act(async () => { root.render(createElement(Harness)); });
    await act(async () => {
      await files.connect({ host: "test-peer", username: "", defaultRemoteDir: "/chosen" });
    });
    await act(async () => { expect(await files.uploadFromClipboard()).toBe("submitted"); });
    expect(clipboardTransfer.paths).toHaveBeenCalledWith("clipboard-session");
    expect(clipboardTransfer.upload).toHaveBeenCalledWith(
      "clipboard-session", ["C:/home/copied.txt"], "/chosen", undefined, undefined,
    );
    expect(files.transfers).toMatchObject([{ id: "clipboard-upload", name: "copied.txt", state: "queued" }]);

    let finishRead!: (paths: string[]) => void;
    clipboardTransfer.paths.mockReturnValueOnce(new Promise((resolve) => { finishRead = resolve; }));
    const pending = files.uploadFromClipboard();
    await act(async () => { files.suspend(); });
    finishRead(["C:/home/stale.txt"]);
    await expect(pending).resolves.toBe("failed");
    expect(clipboardTransfer.upload).toHaveBeenCalledOnce();
  } finally {
    act(() => root.unmount());
  }
});
