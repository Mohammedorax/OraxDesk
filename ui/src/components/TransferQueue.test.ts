import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { useFiles, type Transfer } from "../hooks/useFiles";
import { I18nProvider, tNow } from "../lib/i18n";
import { FilePanel, TransferQueue } from "./FilePanel";
import { QuickFilePanel } from "./QuickFilePanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it("shows bytes sent out of the total and waits for completion before showing 100%", async () => {
  const host = document.createElement("div");
  const root = createRoot(host);
  const total = 96 * 1024 ** 2;
  const running: Transfer = {
    id: "test-upload", name: "large.bin", direction: "upload", total,
    transferred: total / 4, bytesPerSec: 1024 ** 2, state: "running",
    error: null, startedAt: 0, endedAt: null,
  };
  async function render(transfer: Transfer) {
    await act(async () => {
      root.render(createElement(I18nProvider, { children: createElement(TransferQueue, {
        files: {
          conn: { state: "idle" }, transfers: [transfer], active: transfer.state === "running" ? [transfer] : [],
          cancel: vi.fn(), retry: vi.fn(), retryAs: vi.fn(async () => false), skipConflict: vi.fn(), clearFinished: vi.fn(),
        },
      }) }));
    });
  }
  try {
    await render(running);
    expect(host.textContent).toContain("25% · 24 MB / 96 MB");
    await render({ ...running, total: 0 });
    const indeterminate = host.querySelector('[role="progressbar"]');
    expect(indeterminate).not.toBeNull();
    expect(indeterminate?.hasAttribute("aria-valuenow")).toBe(false);
    expect(indeterminate?.querySelector("span")?.style.width).toBe("35%");
    expect(host.textContent).toContain("24 MB");
    await render({ ...running, total: 0, state: "completed", endedAt: 1 });
    expect(host.querySelector('bdi[dir="ltr"]')?.textContent).toBe("100% · 24 MB");
    await render({ ...running, transferred: total });
    expect(host.querySelector('[role="progressbar"]')?.getAttribute("aria-valuenow")).toBe("99");
    await render({ ...running, transferred: total, state: "completed", endedAt: 1 });
    expect(host.querySelector('[role="progressbar"]')).toBeNull();
    expect(host.querySelector('bdi[dir="ltr"]')?.textContent).toBe("100% · 96 MB");
  } finally {
    act(() => root.unmount());
  }
});

it("labels Boundary transfers without showing a raw identity and retains the SFTP address", async () => {
  const host = document.createElement("div");
  const root = createRoot(host);
  function ConnectedPanel({ transport }: { transport: "boundary" | "sftp" }) {
    const files = useFiles("test-session", false, transport === "boundary");
    return createElement(FilePanel, {
      files: { ...files, conn: { state: "connected", host: "remote-host", username: "operator", home: "/" } },
      hostName: "Test computer", onClose: vi.fn(), transport,
    });
  }
  async function render(transport: "boundary" | "sftp") {
    await act(async () => {
      root.render(createElement(I18nProvider, { children: createElement(ConnectedPanel, { transport }) }));
    });
  }
  try {
    await render("boundary");
    expect(host.querySelector('bdi[dir="ltr"]')?.textContent).toBe("Boundary");
    expect(host.textContent).not.toContain("operator@remote-host");
    await render("sftp");
    expect(host.querySelector('bdi[dir="ltr"]')?.textContent).toBe("operator@remote-host · SFTP");
  } finally {
    act(() => root.unmount());
  }
});

it("only requests copied files when the connected panel has a destination", async () => {
  const host = document.createElement("div");
  const root = createRoot(host);
  const uploadFromClipboard = vi.fn(async () => "empty" as const);
  function Panel({ path }: { path: string }) {
    const files = useFiles("test-session", false, true);
    return createElement(FilePanel, {
      files: {
        ...files,
        conn: { state: "connected", host: "remote-host", username: "", home: "/" },
        remote: { ...files.remote, path },
        uploadFromClipboard,
      },
      hostName: "Test computer",
      onClose: vi.fn(),
      transport: "boundary",
    });
  }
  async function render(path: string) {
    await act(async () => {
      root.render(createElement(I18nProvider, { children: createElement(Panel, { path }) }));
    });
    return Array.from(host.querySelectorAll("button")).find((button) => button.textContent === tNow()("files.paste"))!;
  }
  try {
    expect((await render("")).disabled).toBe(true);
    const paste = await render("/work");
    expect(paste.disabled).toBe(false);
    expect(uploadFromClipboard).not.toHaveBeenCalled();
    await act(async () => { paste.click(); });
    expect(uploadFromClipboard).toHaveBeenCalledOnce();
    expect(host.textContent).toContain(tNow()("files.clipboardEmpty"));
    const remote = Array.from(host.querySelectorAll('[role="listbox"]'))[1]!;
    await act(async () => {
      remote.dispatchEvent(new KeyboardEvent("keydown", { code: "KeyV", key: "v", ctrlKey: true, bubbles: true }));
    });
    expect(uploadFromClipboard).toHaveBeenCalledTimes(2);
  } finally {
    act(() => root.unmount());
  }
});

it("reviews copied file names and the remote folder before the quick panel starts an upload", async () => {
  const host = document.createElement("div");
  const root = createRoot(host);
  const readClipboardFiles = vi.fn(async () => ["C:/QA/large.bin"]);
  const upload = vi.fn(async () => true);
  function Panel() {
    const files = useFiles("quick-clipboard-session", false, true);
    return createElement(QuickFilePanel, {
      files: {
        ...files,
        conn: { state: "connected", host: "remote-host", username: "", home: "/home" },
        remote: { ...files.remote, path: "/chosen" },
        readClipboardFiles,
        upload,
      },
      host: "Test computer",
      onClose: vi.fn(),
      onManage: vi.fn(),
    });
  }
  function button(label: string) {
    return Array.from(host.querySelectorAll("button")).find((candidate) => candidate.textContent === label)!;
  }
  try {
    await act(async () => {
      root.render(createElement(I18nProvider, { children: createElement(Panel) }));
    });
    expect(readClipboardFiles).not.toHaveBeenCalled();
    await act(async () => { button(tNow()("session.selectCopiedFiles")).click(); });
    expect(readClipboardFiles).toHaveBeenCalledOnce();
    expect(host.textContent).toContain("large.bin");
    expect(host.textContent).toContain("/chosen");
    expect(upload).not.toHaveBeenCalled();
    await act(async () => { button(tNow()("session.queueFiles")).click(); });
    expect(upload).toHaveBeenCalledExactlyOnceWith(["C:/QA/large.bin"], "/chosen");
  } finally {
    act(() => root.unmount());
  }
});
