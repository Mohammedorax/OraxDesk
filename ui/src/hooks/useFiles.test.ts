import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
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

it("keeps the last byte count when a transfer completes with an unknown total", () => {
  const key = { sessionId: "session", id: "file" };
  const progress = applyEvent([], { ...key, type: "progress", transferred: 8_388_608, total: 0, bytesPerSec: 1_048_576 });
  const completed = applyEvent(progress, { ...key, type: "completed" });
  expect(completed[0]).toMatchObject({ state: "completed", transferred: 8_388_608, total: 0 });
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
