/**
 * Dual-pane file manager + transfer queue (PRD/08 §3.2).
 *
 * Local pane left, remote pane right, the established convention (TightVNC,
 * UltraVNC, RealVNC, RustDesk all do this); we deliberately don't innovate on
 * the layout. Below the panes sits the transfer queue with per-item progress,
 * speed, ETA and cancel, plus the session's completed-transfer log.
 *
 * Everything the remote sends (file names, error text) is rendered as text
 * only. Paths are never assembled here from remote data, they go straight
 * back to Rust, which normalises them and rejects `..` traversal.
 */
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  breadcrumbs,
  isHidden,
  sortEntries,
  type FilesApi,
  type Pane,
  type PaneEntry,
  type PaneState,
  isActiveTransfer,
  type Transfer,
} from "../hooks/useFiles";
import { usePaneVisible } from "./Pane";
import { Dialog } from "./primitives";
import { pickLocalDirectory, pickLocalFiles } from "../lib/tauri";
import { useLang, useT, type Translate } from "../lib/i18n";
import { classNames, fingerprintMnemonic } from "../lib/util";
import {
  IconAlert,
  IconChevronRight,
  IconFile,
  IconFolder,
  IconEye,
  IconLock,
  IconPlus,
  IconRefresh,
  IconTrash,
  IconX,
} from "./icons";

export interface FilePanelProps {
  files: FilesApi;
  /** Display name of the remote computer, for headings and the drop overlay. */
  hostName: string;
  onClose: () => void;
  transport: "boundary" | "sftp";
}

// --------------------------------------------------------------- formatting

export function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "-";
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = n / 1024;
  let i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i++;
  }
  return `${value < 10 ? value.toFixed(1) : Math.round(value)} ${units[i]}`;
}

export function formatRate(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return "-";
  return `${formatBytes(bytesPerSec)}/s`;
}

export function formatEta(transferred: number, total: number, bytesPerSec: number): string {
  if (bytesPerSec <= 0 || total <= transferred) return "-";
  const secs = Math.round((total - transferred) / bytesPerSec);
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m ${secs % 60}s`;
  return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`;
}

/**
 * When a file changed, in the app's language.
 *
 * The locale used to be `undefined`, which means the BROWSER's locale, and
 * the browser's locale is the operating system's. A person whose interface
 * is in Arabic and whose machine is in English read month names in English on
 * a screen that is otherwise in Arabic, and the panel is read while a
 * transfer is running.
 */
function formatWhen(ts: number | null, lang: string): string {
  if (!ts) return "-";
  const d = new Date(ts * 1000);
  if (Number.isNaN(d.getTime())) return "-";
  return d.toLocaleString(lang, {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

// ------------------------------------------------------------------- panel

export function FilePanel({ files, hostName, onClose, transport }: FilePanelProps): ReactNode {
  const t = useT();
  const [focused, setFocused] = useState<Pane>("local");
  const [renaming, setRenaming] = useState<{ pane: Pane; path: string; name: string } | null>(null);
  const [creating, setCreating] = useState<{ pane: Pane; name: string } | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<{ pane: Pane; paths: string[] } | null>(null);
  const [pasteStatus, setPasteStatus] = useState<"reading" | "empty" | "failed" | null>(null);

  const conn = files.conn;
  const busy = conn.state === "connecting";
  const owns = usePaneVisible();

  // Esc closes the panel unless a nested prompt owns it. Only in the focused
  // pane: the listener is on `window`, so neither hiding the pane nor sitting
  // beside the pane in use reaches it, and it would otherwise answer an Escape
  // meant for whichever session the user is actually working in.
  useEffect(() => {
    if (!owns) return;
    const onKey = (e: KeyboardEvent): void => {
      if (e.key !== "Escape") return;
      if (renaming || creating || confirmDelete) {
        setRenaming(null);
        setCreating(null);
        setConfirmDelete(null);
        e.stopPropagation();
        return;
      }
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose, owns, renaming, creating, confirmDelete]);

  const activePane = focused === "local" ? files.local : files.remote;
  const canTransfer = conn.state === "connected";
  const allowFolderTransfers = transport === "sftp";
  const hasSelectedLocalFolder = !allowFolderTransfers && files.local.entries.some(
    (entry) => entry.isDir && files.local.selected.includes(entry.path),
  );
  const hasSelectedRemoteFolder = !allowFolderTransfers && files.remote.entries.some(
    (entry) => entry.isDir && files.remote.selected.includes(entry.path),
  );
  const canDownload = canTransfer && !hasSelectedRemoteFolder && files.remote.selected.length > 0;

  const doUpload = useCallback(async (): Promise<void> => {
    if (!canTransfer || hasSelectedLocalFolder) return;
    const chosen =
      files.local.selected.length > 0 ? files.local.selected : await pickLocalFiles();
    await files.upload(chosen);
  }, [canTransfer, hasSelectedLocalFolder, files]);

  const doDownload = useCallback(async (): Promise<void> => {
    if (!canDownload) return;
    const dir = files.local.path || (await pickLocalDirectory());
    if (!dir) return;
    await files.download(files.remote.selected, dir);
  }, [canDownload, files]);

  const pasteFiles = async (): Promise<void> => {
    if (!canTransfer || !files.remote.path || pasteStatus === "reading") return;
    setPasteStatus("reading");
    const result = await files.uploadFromClipboard();
    setPasteStatus(result === "submitted" ? null : result);
  };

  return (
    <div
      className="fade-in absolute inset-0 z-30 flex flex-col bg-scrim"
      role="dialog"
      aria-modal="true"
      aria-label={t("files.title", { host: hostName })}
      onPointerDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="@container m-auto flex h-[min(88vh,760px)] w-[min(96vw,1180px)] max-w-full flex-col overflow-hidden rounded-lg border border-subtle bg-surface shadow-(--shadow-pop)">
        {/* ------------------------------------------------------- header */}
        <div className="flex items-center justify-between border-b border-subtle px-4 py-2.5">
          <h2 className="truncate text-sm font-semibold text-primary">
            {t("files.title", { host: hostName })}
          </h2>
          <div className="flex items-center gap-2">
            {conn.state === "connected" ? (
              <bdi dir="ltr" className="text-2xs text-tertiary">
                {transport === "boundary" ? "Boundary" : `${conn.username}@${conn.host} · SFTP`}
              </bdi>
            ) : null}
            <button
              type="button"
              aria-label={t("files.close")}
              className="rounded-sm p-1 text-tertiary hover:text-primary"
              onClick={onClose}
            >
              <IconX size={16} />
            </button>
          </div>
        </div>

        {/* --------------------------------------------------- connection */}
        {conn.state === "host-key-prompt" ? (
          <HostKeyPrompt
            host={conn.host}
            port={conn.port}
            keyType={conn.keyType}
            fingerprint={conn.fingerprint}
            onAccept={() => files.acceptHostKey(conn.fingerprint)}
            onCancel={onClose}
          />
        ) : null}

        {conn.state === "host-key-changed" ? (
          <HostKeyChanged
            host={conn.host}
            port={conn.port}
            expected={conn.expected}
            actual={conn.actual}
            onClose={onClose}
          />
        ) : null}

        {conn.state === "error" ? (
          <div className="border-b border-subtle bg-danger-subtle px-4 py-2.5 text-sm text-danger">
            {conn.message}
          </div>
        ) : null}
        {pasteStatus === "empty" || pasteStatus === "failed" ? (
          <p role="status" className="border-b border-subtle px-4 py-2 text-sm text-secondary">
            {t(pasteStatus === "empty" ? "files.clipboardEmpty" : "files.clipboardFailed")}
          </p>
        ) : null}

        {/* -------------------------------------------------------- panes */}
        <div className="flex min-h-0 flex-1 flex-col @[800px]:flex-row">
          <div className="flex shrink-0 gap-2 border-b border-subtle px-3 py-2 @[800px]:hidden" role="group" aria-label={t("files.panes")}>
            {(["local", "remote"] as const).map((pane) => (
              <button
                key={pane}
                type="button"
                className={classNames("min-w-0 flex-1 truncate px-2 py-1 text-xs", focused === pane ? "btn-primary" : "btn-secondary")}
                aria-pressed={focused === pane}
                onClick={() => setFocused(pane)}
              >
                {pane === "local" ? t("files.localPane") : t("files.remotePane", { host: hostName })}
              </button>
            ))}
          </div>
          <FilePane
            pane="local"
            title={t("files.localPane")}
            state={files.local}
            files={files}
            focused={focused === "local"}
            onFocus={() => setFocused("local")}
            renaming={renaming?.pane === "local" ? renaming : null}
            setRenaming={setRenaming}
            onRequestDelete={(paths) => setConfirmDelete({ pane: "local", paths })}
            disabled={false}
          />

          {/* transfer buttons live between the panes, arrows pointing the
              way the bytes go */}
          <div className="order-last flex shrink-0 flex-wrap items-center justify-center gap-2 border-t border-subtle bg-inset/40 p-2 @[800px]:order-none @[800px]:w-24 @[800px]:flex-col @[800px]:border-x @[800px]:border-t-0">
            <button
              type="button"
              className="btn-primary px-2 py-1.5 text-xs @[800px]:w-full"
              disabled={!canTransfer || busy || hasSelectedLocalFolder}
              title={
                canTransfer
                  ? t("files.uploadTitle")
                  : t("files.uploadTitleDisconnected")
              }
              onClick={() => void doUpload()}
            >
              {t("files.upload")}
            </button>
            <button
              type="button"
              className="btn-secondary px-2 py-1.5 text-xs @[800px]:w-full"
              disabled={!canTransfer || !files.remote.path || pasteStatus === "reading"}
              title={t("files.pasteTitle")}
              onClick={() => void pasteFiles()}
            >
              {t("files.paste")}
            </button>
            <button
              type="button"
              className="btn-secondary px-2 py-1.5 text-xs @[800px]:w-full"
              disabled={!canDownload}
              title={t("files.downloadTitle")}
              onClick={() => void doDownload()}
            >
              {t("files.download")}
            </button>
          </div>
          <FilePane
            pane="remote"
            title={t("files.remotePane", { host: hostName })}
            state={files.remote}
            files={files}
            focused={focused === "remote"}
            onFocus={() => setFocused("remote")}
            renaming={renaming?.pane === "remote" ? renaming : null}
            setRenaming={setRenaming}
            onRequestDelete={(paths) => setConfirmDelete({ pane: "remote", paths })}
            disabled={conn.state !== "connected"}
            onPasteFiles={canTransfer && files.remote.path ? pasteFiles : undefined}
          />
        </div>

        {hasSelectedLocalFolder || hasSelectedRemoteFolder ? (
          <p role="status" className="px-3 py-1 text-xs text-secondary">{t("files.folderTransferUnavailable")}</p>
        ) : null}

        {/* ------------------------------------------------------ toolbar */}
        <div className="flex flex-wrap items-center gap-2 border-t border-subtle px-3 py-2">
          <button
            type="button"
            className="btn-secondary px-2.5 py-1 text-xs"
            disabled={focused === "remote" && conn.state !== "connected"}
            onClick={() => setCreating({ pane: focused, name: t("files.newFolder") })}
          >
            <IconPlus size={13} className="me-1 inline" />
            {t("files.newFolder")}
          </button>
          <button
            type="button"
            className="btn-secondary px-2.5 py-1 text-xs"
            disabled={activePane.selected.length !== 1}
            onClick={() => {
              const path = activePane.selected[0];
              const entry = activePane.entries.find((e) => e.path === path);
              if (entry) setRenaming({ pane: focused, path, name: entry.name });
            }}
          >
            {t("files.renameF2")}
          </button>
          <button
            type="button"
            className="btn-secondary px-2.5 py-1 text-xs text-danger"
            disabled={activePane.selected.length === 0}
            onClick={() => setConfirmDelete({ pane: focused, paths: activePane.selected })}
          >
            <IconTrash size={13} className="me-1 inline" />
            {t("files.delete")}
          </button>
          {/*
            The local pane may only change things in a folder the user has
            allowed, and the home directory is allowed by default. A second
            drive, or a folder of project files, is not: the user picks it
            here, in the NATIVE dialog, and the grant is a decision rather
            than a request.
          */}
          {focused === "local" ? (
            <button
              type="button"
              className="btn-secondary px-2.5 py-1 text-xs"
              onClick={() => void files.allowLocal()}
            >
              {t("files.allowFolder")}
            </button>
          ) : null}
          <span className="flex-1" />
          <span className="hidden text-2xs text-tertiary @[540px]:block">
            {t("files.keysHint")}
          </span>
        </div>

        {/* -------------------------------------------------------- queue */}
        <TransferQueue files={files} />
      </div>

      {creating ? (
        <NamePrompt
          title={
            creating.pane === "local"
              ? t("files.newFolderLocal")
              : t("files.newFolderRemote")
          }
          initial={creating.name}
          confirmLabel={t("library.create")}
          onCancel={() => setCreating(null)}
          onConfirm={(name) => {
            void files.mkdir(creating.pane, name);
            setCreating(null);
          }}
        />
      ) : null}

      {renaming ? (
        <NamePrompt
          title={t("files.rename")}
          initial={renaming.name}
          confirmLabel={t("files.rename")}
          onCancel={() => setRenaming(null)}
          onConfirm={(name) => {
            void files.rename(renaming.pane, renaming.path, name);
            setRenaming(null);
          }}
        />
      ) : null}

      {confirmDelete ? (
        <ConfirmDelete
          count={confirmDelete.paths.length}
          where={
            confirmDelete.pane === "local" ? t("files.deleteWhereLocal") : hostName
          }
          onCancel={() => setConfirmDelete(null)}
          onConfirm={() => {
            void files.remove(confirmDelete.pane, confirmDelete.paths);
            setConfirmDelete(null);
          }}
        />
      ) : null}
    </div>
  );
}

// -------------------------------------------------------------------- pane

interface FilePaneProps {
  onPasteFiles?: () => Promise<void>;
  pane: Pane;
  title: string;
  state: PaneState;
  files: FilesApi;
  focused: boolean;
  disabled: boolean;
  onFocus: () => void;
  renaming: { pane: Pane; path: string; name: string } | null;
  setRenaming: (v: { pane: Pane; path: string; name: string } | null) => void;
  onRequestDelete: (paths: string[]) => void;
}

function FilePane({
  pane,
  title,
  state,
  files,
  focused,
  disabled,
  onFocus,
  setRenaming,
  onRequestDelete,
  onPasteFiles,
}: FilePaneProps): ReactNode {
  const t = useT();
  const lang = useLang();
  const listRef = useRef<HTMLDivElement>(null);
  const [cursor, setCursor] = useState(0);

  const visible = useMemo(() => {
    const filtered = state.showHidden ? state.entries : state.entries.filter((e) => !isHidden(e.name));
    return sortEntries(filtered, state.sort, state.sortAsc);
  }, [state.entries, state.showHidden, state.sort, state.sortAsc]);

  useEffect(() => {
    setCursor(0);
  }, [state.path]);

  const toggle = useCallback(
    (entry: PaneEntry, e: React.MouseEvent): void => {
      const additive = e.metaKey || e.ctrlKey;
      const range = e.shiftKey;
      const index = visible.findIndex((v) => v.path === entry.path);
      if (range && state.selected.length > 0) {
        const anchor = visible.findIndex((v) => v.path === state.selected[state.selected.length - 1]);
        const [from, to] = anchor < index ? [anchor, index] : [index, anchor];
        files.setSelection(
          pane,
          visible.slice(Math.max(0, from), to + 1).map((v) => v.path),
        );
      } else if (additive) {
        files.setSelection(
          pane,
          state.selected.includes(entry.path)
            ? state.selected.filter((p) => p !== entry.path)
            : [...state.selected, entry.path],
        );
      } else {
        files.setSelection(pane, [entry.path]);
      }
      setCursor(Math.max(0, index));
    },
    [files, pane, state.selected, visible],
  );

  const open = useCallback(
    (entry: PaneEntry): void => {
      if (entry.isDir) files.navigate(pane, entry.path);
    },
    [files, pane],
  );

  const onKeyDown = useCallback(
    (e: React.KeyboardEvent): void => {
      const mod = e.metaKey || e.ctrlKey;
      if (onPasteFiles && mod && !e.altKey && !e.shiftKey && e.code === "KeyV") {
        e.preventDefault();
        if (!e.repeat) void onPasteFiles();
        return;
      }
      if (mod && e.key.toLowerCase() === "a") {
        e.preventDefault();
        files.setSelection(pane, visible.map((v) => v.path));
        return;
      }
      switch (e.key) {
        case "ArrowDown": {
          e.preventDefault();
          const next = Math.min(visible.length - 1, cursor + 1);
          setCursor(next);
          if (visible[next]) files.setSelection(pane, [visible[next].path]);
          break;
        }
        case "ArrowUp": {
          e.preventDefault();
          const next = Math.max(0, cursor - 1);
          setCursor(next);
          if (visible[next]) files.setSelection(pane, [visible[next].path]);
          break;
        }
        case "Enter": {
          e.preventDefault();
          const entry = visible[cursor];
          if (entry) open(entry);
          break;
        }
        case "Backspace":
          e.preventDefault();
          files.goUp(pane);
          break;
        case "F2": {
          e.preventDefault();
          const entry = visible[cursor];
          if (entry) setRenaming({ pane, path: entry.path, name: entry.name });
          break;
        }
        case "Delete":
        case "Del": {
          e.preventDefault();
          if (state.selected.length > 0) onRequestDelete(state.selected);
          break;
        }
        default:
          break;
      }
    },
    [cursor, files, onPasteFiles, onRequestDelete, open, pane, setRenaming, state.selected, visible],
  );

  const crumbs = breadcrumbs(state.path);

  return (
    <section
      className={classNames(
        "min-h-0 min-w-0 flex-1 flex-col @[800px]:flex",
        focused ? "flex bg-surface" : "hidden bg-surface/70",
      )}
      aria-label={title}
      onPointerDown={() => {
        onFocus();
        listRef.current?.focus();
      }}
    >
      <header className="flex items-center gap-2 border-b border-subtle px-3 py-1.5">
        <span className="shrink-0 text-2xs font-medium uppercase tracking-wide text-tertiary">
          {title}
        </span>
        <span className="flex-1" />
        <button
          type="button"
          className={classNames(
            "rounded-sm p-1",
            state.showHidden ? "text-accent" : "text-tertiary hover:text-primary",
          )}
          aria-pressed={state.showHidden}
          title={state.showHidden ? t("files.hideHidden") : t("files.showHidden")}
          onClick={() => files.setShowHidden(pane, !state.showHidden)}
        >
          <IconEye size={14} />
        </button>
        <button
          type="button"
          className="rounded-sm p-1 text-tertiary hover:text-primary"
          title={t("gethelp.refresh")}
          onClick={() => files.refresh(pane)}
        >
          <IconRefresh size={14} />
        </button>
      </header>

      {/* breadcrumbs */}
      <nav className="flex flex-wrap items-center gap-0.5 border-b border-subtle px-3 py-1 text-xs" aria-label={t("files.locationAria", { pane: title })}>
        {crumbs.length === 0 ? (
          <span className="text-tertiary">-</span>
        ) : (
          crumbs.map((c, i) => (
            <span key={`${c.path}-${i}`} className="flex items-center">
              {i > 0 ? <IconChevronRight size={11} className="text-tertiary" /> : null}
              <button
                type="button"
                className="max-w-40 truncate rounded-sm px-1 py-0.5 text-secondary hover:bg-inset hover:text-primary"
                onClick={() => files.navigate(pane, c.path)}
              >
                {c.label}
              </button>
            </span>
          ))
        )}
      </nav>

      {/* column headers / sort */}
      <div className="grid grid-cols-[minmax(0,1fr)_4rem] items-center gap-2 border-b border-subtle px-3 py-1 text-2xs text-tertiary @[540px]:grid-cols-[minmax(0,1fr)_5rem_9rem]">
        <SortButton label={t("files.colName")} active={state.sort === "name"} asc={state.sortAsc} onClick={() => files.setSort(pane, "name")} />
        <SortButton label={t("files.colSize")} active={state.sort === "size"} asc={state.sortAsc} onClick={() => files.setSort(pane, "size")} align="right" />
        <span className="hidden @[540px]:contents">
          <SortButton label={t("files.colModified")} active={state.sort === "date"} asc={state.sortAsc} onClick={() => files.setSort(pane, "date")} align="right" />
        </span>
      </div>

      {/* rows */}
      <div
        ref={listRef}
        tabIndex={0}
        role="listbox"
        aria-multiselectable="true"
        aria-label={t("files.filesAria", { pane: title })}
        className="min-h-0 flex-1 overflow-y-auto outline-none"
        onKeyDown={onKeyDown}
      >
        {disabled ? (
          <p className="p-4 text-xs text-tertiary">
            {t("files.notConnected")}
          </p>
        ) : state.loading ? (
          <p className="p-4 text-xs text-tertiary">{t("files.loading")}</p>
        ) : state.error ? (
          <p className="flex items-start gap-2 p-4 text-xs text-danger">
            <IconAlert size={14} className="mt-px shrink-0" />
            <span className="min-w-0 break-words">{state.error}</span>
          </p>
        ) : visible.length === 0 ? (
          <p className="p-4 text-xs text-tertiary">{t("files.emptyFolder")}</p>
        ) : (
          visible.map((entry, i) => {
            const selected = state.selected.includes(entry.path);
            return (
              <div
                key={entry.path}
                role="option"
                aria-selected={selected}
                tabIndex={-1}
                className={classNames(
                  "grid cursor-default grid-cols-[minmax(0,1fr)_4rem] items-center gap-2 px-3 py-1 text-xs @[540px]:grid-cols-[minmax(0,1fr)_5rem_9rem]",
                  selected ? "bg-accent/15 text-primary" : "text-secondary hover:bg-inset",
                  i === cursor && focused ? "ring-1 ring-inset ring-(--accent)" : "",
                )}
                onClick={(e) => toggle(entry, e)}
                onDoubleClick={() => open(entry)}
              >
                <span className="flex min-w-0 items-center gap-1.5">
                  <span className={entry.isDir ? "text-accent" : "text-tertiary"}>
                    {entry.isDir ? <IconFolder size={14} /> : <IconFile size={14} />}
                  </span>
                  <span className="truncate">{entry.name}</span>
                  {entry.isSymlink ? <span className="shrink-0 text-2xs text-tertiary">↗</span> : null}
                </span>
                <span className="text-end tabular-nums text-tertiary">
                  {entry.isDir ? "-" : formatBytes(entry.size)}
                </span>
                <span className="hidden truncate text-end tabular-nums text-tertiary @[540px]:block">
                  {formatWhen(entry.modified, lang)}
                </span>
              </div>
            );
          })
        )}
      </div>

      <footer className="border-t border-subtle px-3 py-1 text-2xs text-tertiary">
        {t.plural("files.item", visible.length)}
        {state.selected.length > 0
          ? ` · ${t.plural("files.selectedCount", state.selected.length)}`
          : ""}
      </footer>
    </section>
  );
}

function SortButton({
  label,
  active,
  asc,
  onClick,
  align = "left",
}: {
  label: string;
  active: boolean;
  asc: boolean;
  onClick: () => void;
  align?: "left" | "right";
}): ReactNode {
  return (
    <button
      type="button"
      className={classNames(
        "rounded-sm px-1 py-0.5 hover:text-primary",
        active ? "text-accent" : "",
        align === "right" ? "text-end" : "text-start",
      )}
      onClick={onClick}
    >
      {label}
      {active ? (asc ? " ▲" : " ▼") : ""}
    </button>
  );
}

// ------------------------------------------------------------------ queue

type TransferQueueFiles = Pick<FilesApi,
  "active" | "transfers" | "conn" | "cancel" | "retry" | "retryAs" | "skipConflict" | "clearFinished"
>;

export function TransferQueue({ files }: { files: TransferQueueFiles }): ReactNode {
  const t = useT();
  const [resolveConflict, setResolveConflict] = useState<Transfer | null>(null);
  const running = files.active;
  const finished = files.transfers.filter((t) => !isActiveTransfer(t));

  return (
    <div className="max-h-56 shrink-0 overflow-y-auto border-t border-subtle bg-inset/30">
      <div className="flex items-center gap-2 px-3 py-1.5">
        <span className="text-2xs font-medium uppercase tracking-wide text-tertiary">
          {t("files.transfers")}
          {running.length > 0 ? t("files.activeCount", { count: running.length }) : ""}
        </span>
        <span className="flex-1" />
        {finished.length > 0 ? (
          <button
            type="button"
            className="text-2xs text-tertiary hover:text-primary"
            onClick={files.clearFinished}
          >
            {t("files.clearCompleted")}
          </button>
        ) : null}
      </div>

      {files.transfers.length === 0 ? (
        <p className="px-3 pb-2 text-2xs text-tertiary">
          {t("files.noTransfers")}
        </p>
      ) : (
        <ul className="space-y-0.5 px-3 pb-2">
          {files.transfers.map((t) => (
            <TransferRow
              key={t.id}
              transfer={t}
              onCancel={() => files.cancel(t.id)}
              onRetry={() => files.retry(t.id)}
              onSaveAs={() => setResolveConflict(t)}
              onSkip={() => files.skipConflict(t.id)}
              canSaveAs={files.conn.state === "connected"}
            />
          ))}
        </ul>
      )}
      {resolveConflict ? (
        <TransferNamePrompt
          key={resolveConflict.id}
          original={resolveConflict.name}
          direction={resolveConflict.direction}
          onClose={() => setResolveConflict(null)}
          onSave={(name) => files.retryAs(resolveConflict.id, name)}
        />
      ) : null}
    </div>
  );
}

function TransferNamePrompt({ original, direction, onClose, onSave }: {
  original: string;
  direction: Transfer["direction"];
  onClose: () => void;
  onSave: (name: string) => Promise<boolean>;
}): ReactNode {
  const t = useT();
  const title = t(direction === "upload" ? "files.uploadAs" : "files.saveDownloadAs");
  const [name, setName] = useState(() => {
    const dot = original.lastIndexOf(".");
    return dot > 0 ? `${original.slice(0, dot)} (1)${original.slice(dot)}` : `${original} (1)`;
  });
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  const trimmed = name.trim();
  const valid = trimmed.length > 0 && trimmed !== original && !/^\.+$/.test(trimmed) && !/[/\\]/.test(trimmed);
  const close = () => { if (!pending) onClose(); };
  return (
    <Dialog title={title} onClose={close} width={380}>
      <form className="space-y-3 p-4" onSubmit={async (event) => {
        event.preventDefault();
        if (!valid || pending) return;
        setPending(true);
        setFailed(false);
        if (await onSave(trimmed)) onClose();
        else setFailed(true);
        setPending(false);
      }}>
        <input data-autofocus className="field w-full" dir="auto" value={name} readOnly={pending}
          aria-label={title} onChange={(event) => {
            setName(event.target.value);
            setFailed(false);
          }} />
        {!valid || failed ? (
          <p role="status" className="text-xs text-warning">
            {t(failed ? "files.transferAsFailed" : "files.chooseDifferentName")}
          </p>
        ) : null}
        <div className="flex flex-wrap justify-end gap-2">
          <button type="button" className="btn-secondary" disabled={pending} onClick={close}>{t("host.cancel")}</button>
          <button type="submit" className="btn-primary" disabled={!valid || pending}>{t("files.keepBoth")}</button>
        </div>
      </form>
    </Dialog>
  );
}

function TransferRow({
  transfer,
  onCancel,
  onRetry,
  onSaveAs,
  onSkip,
  canSaveAs,
}: {
  transfer: Transfer;
  onCancel: () => void;
  onRetry: () => void;
  onSaveAs: () => void;
  onSkip: () => void;
  canSaveAs: boolean;
}): ReactNode {
  const t = useT();
  const hasTotal = transfer.total > 0;
  const completed = transfer.state === "completed";
  const pct = completed ? 100 : hasTotal
    ? Math.max(0, Math.min(99, Math.floor((transfer.transferred / transfer.total) * 100)))
    : 0;
  const running = transfer.state === "running";
  const indeterminate = running && !hasTotal;
  const tone =
    transfer.state === "failed"
      ? "bg-danger"
      : transfer.state === "cancelled"
        ? "bg-tertiary"
        : transfer.state === "completed"
          ? "bg-success"
          : "bg-accent";

  return (
    <li className="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-sm px-1 py-1 text-2xs">
      <span className="text-tertiary" aria-hidden="true">
        {transfer.direction === "upload" ? "↑" : "↓"}
      </span>
      <span className="min-w-0 flex-1 basis-24">
        <span dir="auto" className="block break-words text-secondary">{transfer.name}</span>
        <span className="mt-0.5 block h-1 overflow-hidden rounded-pill bg-inset"
          role={running ? "progressbar" : undefined}
          aria-label={running ? transfer.name : undefined}
          aria-valuenow={running && hasTotal ? pct : undefined}>
          <span
            className={classNames("block h-full", tone, indeterminate && "motion-safe:animate-pulse")}
            style={{ width: indeterminate ? "35%" : `${pct}%` }}
          />
        </span>
      </span>
      <span className="tabular-nums text-tertiary">
        {running ? (
          <bdi dir="ltr">
            {hasTotal
              ? `${pct}% · ${formatBytes(transfer.transferred)} / ${formatBytes(transfer.total)}`
              : formatBytes(transfer.transferred)}
          </bdi>
        ) : completed ? (
          <>{t("files.done")} · <bdi dir="ltr">100% · {formatBytes(hasTotal ? transfer.total : transfer.transferred)}</bdi></>
        ) : stateLabel(t, transfer)}
      </span>
      <bdi dir="ltr" className="tabular-nums text-tertiary">{running ? formatRate(transfer.bytesPerSec) : ""}</bdi>
      <bdi dir="ltr" className="tabular-nums text-tertiary">
        {running && hasTotal ? formatEta(transfer.transferred, transfer.total, transfer.bytesPerSec) : ""}
      </bdi>
      {isActiveTransfer(transfer) ? (
        <button
          type="button"
          aria-label={t("files.cancelTransfer", { name: transfer.name })}
          title={t("host.cancel")}
          className="justify-self-end rounded-sm p-0.5 text-tertiary hover:text-danger"
          onClick={onCancel}
        >
          <IconX size={12} />
        </button>
      ) : !transfer.destinationConflict && (transfer.state === "failed" || transfer.state === "interrupted") ? (
        <button
          type="button"
          aria-label={t("files.retryTransfer", { name: transfer.name })}
          title={t("files.retryTransfer", { name: transfer.name })}
          className="justify-self-end rounded-sm p-0.5 text-tertiary hover:text-accent"
          onClick={onRetry}
        >
          <IconRefresh size={12} />
        </button>
      ) : (
        <span />
      )}
      {transfer.state === "failed" && transfer.error && (
        <span className="basis-full break-words ps-5 text-danger">{transfer.error}</span>
      )}
      {transfer.destinationConflict && (
        <div className="basis-full space-y-1 ps-5">
          <p className="text-warning">{t(transfer.direction === "upload" ? "files.uploadConflict" : "files.downloadConflict")}</p>
          <div className="flex flex-wrap gap-2">
            <button type="button" className="btn-secondary px-2 py-1" onClick={onSaveAs} disabled={!canSaveAs}>
              {t(transfer.direction === "upload" ? "files.uploadAs" : "files.saveDownloadAs")}
            </button>
            <button type="button" className="btn-secondary px-2 py-1" onClick={onSkip}>
              {t(transfer.direction === "upload" ? "files.skipUpload" : "files.skipDownload")}
            </button>
          </div>
        </div>
      )}
      {transfer.state === "interrupted" && (
        <div className="basis-full break-words ps-5">
          <p className="text-warning">{t("files.interruptedExplanation")}</p>
          {transfer.error ? (
            <details className="text-secondary">
              <summary className="cursor-pointer">{t("session.networkDetails")}</summary>
              <p dir="auto">{transfer.error}</p>
            </details>
          ) : null}
        </div>
      )}
      {transfer.restarted && (
        <span className="basis-full break-words ps-5 text-tertiary">{t("files.restartedTransfer")}</span>
      )}
    </li>
  );
}

function stateLabel(t: Translate, transfer: Transfer): string {
  switch (transfer.state) {
    case "queued":
      return t("files.queued");
    case "cancelled":
      return t("files.cancelled");
    case "failed":
      // The raw reason ("i/o error: …") stays available in the row's title,
      // but the line a person reads is the one they can act on.
      return t("files.transferFailed");
    case "interrupted":
      return t("files.interruptedTransfer");
    default:
      return "";
  }
}

// ------------------------------------------------------------- host keys

function HostKeyPrompt({
  host,
  port,
  keyType,
  fingerprint,
  onAccept,
  onCancel,
}: {
  host: string;
  port: number;
  keyType: string;
  fingerprint: string;
  onAccept: () => void;
  onCancel: () => void;
}): ReactNode {
  const t = useT();
  return (
    <div className="border-b border-subtle bg-raised px-4 py-3">
      <p className="flex items-center gap-2 text-sm font-medium text-primary">
        <IconLock size={15} className="text-warning" />
        {t("files.firstConnection", { host, port })}
      </p>
      <p className="mt-1 text-xs text-secondary">
        {t("files.sshUnknown")}
      </p>
      <p className="mono mt-2 break-all text-xs text-primary">
        {keyType} {fingerprint}
      </p>
      <p className="mt-0.5 text-2xs text-tertiary">{fingerprintMnemonic(fingerprint)}</p>
      <div className="mt-3 flex justify-end gap-2">
        <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={onCancel}>
          {t("host.cancel")}
        </button>
        <button type="button" className="btn-primary px-3 py-1 text-xs" onClick={onAccept}>
          {t("files.trustAndConnect")}
        </button>
      </div>
    </div>
  );
}

function HostKeyChanged({
  host,
  port,
  expected,
  actual,
  onClose,
}: {
  host: string;
  port: number;
  expected: string;
  actual: string;
  onClose: () => void;
}): ReactNode {
  const t = useT();
  return (
    <div className="border-b border-danger bg-danger-subtle px-4 py-3">
      <p className="flex items-center gap-2 text-sm font-semibold text-danger">
        <IconAlert size={15} />
        {t("files.identityChanged", { host, port })}
      </p>
      <p className="mt-1 text-xs text-secondary">
        {t("files.transferBlocked")}
      </p>
      <dl className="mono mt-2 space-y-0.5 break-all text-2xs">
        <div>
          <dt className="inline text-tertiary">{t("files.expected")} </dt>
          <dd className="inline text-primary">{expected}</dd>
        </div>
        <div>
          <dt className="inline text-tertiary">{t("session.received")} </dt>
          <dd className="inline text-danger">{actual}</dd>
        </div>
      </dl>
      <div className="mt-3 flex justify-end">
        <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={onClose}>
          {t("about.close")}
        </button>
      </div>
    </div>
  );
}

// --------------------------------------------------------------- prompts

function NamePrompt({
  title,
  initial,
  confirmLabel,
  onConfirm,
  onCancel,
}: {
  title: string;
  initial: string;
  confirmLabel: string;
  onConfirm: (name: string) => void;
  onCancel: () => void;
}): ReactNode {
  const t = useT();
  const [value, setValue] = useState(initial);
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    inputRef.current?.focus();
    inputRef.current?.select();
  }, []);
  const valid = value.trim().length > 0 && !/[/\\]/.test(value) && value !== "." && value !== "..";

  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center bg-scrim">
      <form
        className="w-80 rounded-lg border border-subtle bg-surface p-4 shadow-(--shadow-pop)"
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) onConfirm(value.trim());
        }}
      >
        <p className="mb-2 text-sm font-medium text-primary">{title}</p>
        <input
          ref={inputRef}
          className="field w-full"
          value={value}
          aria-label={title}
          onChange={(e) => setValue(e.target.value)}
        />
        {!valid ? (
          <p className="mt-1 text-2xs text-danger">
            {t("files.badName")}
          </p>
        ) : null}
        <div className="mt-3 flex justify-end gap-2">
          <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={onCancel}>
            {t("host.cancel")}
          </button>
          <button type="submit" className="btn-primary px-3 py-1 text-xs" disabled={!valid}>
            {confirmLabel}
          </button>
        </div>
      </form>
    </div>
  );
}

function ConfirmDelete({
  count,
  where,
  onConfirm,
  onCancel,
}: {
  count: number;
  where: string;
  onConfirm: () => void;
  onCancel: () => void;
}): ReactNode {
  const t = useT();
  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center bg-scrim">
      <div className="w-96 max-w-[calc(100vw-32px)] rounded-lg border border-danger bg-surface p-4 shadow-(--shadow-pop)">
        <p className="text-sm font-semibold text-primary">
          {t.plural("files.deleteConfirm", count, { where })}
        </p>
        <p className="mt-1 text-xs text-secondary">
          {t("files.deleteWarn")}
        </p>
        <div className="mt-3 flex justify-end gap-2">
          <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={onCancel}>
            {t("host.cancel")}
          </button>
          <button
            type="button"
            data-autofocus
            className="btn-primary bg-danger px-3 py-1 text-xs"
            onClick={onConfirm}
          >
            {t("files.delete")}
          </button>
        </div>
      </div>
    </div>
  );
}

// -------------------------------------------------------- drop overlay

/**
 * Full-window overlay shown while files are dragged over the session
 * (PRD/08 §3.1): "Drop to send 3 files to Living Room Mac → ~/Desktop".
 */
export function DropOverlay({
  count,
  hostName,
  remoteDir,
}: {
  count: number;
  hostName: string;
  remoteDir: string;
}): ReactNode {
  const t = useT();
  return (
    <div
      className="fade-in pointer-events-none absolute inset-0 z-40 flex items-center justify-center bg-scrim"
      role="status"
      aria-live="polite"
    >
      <div className="rounded-lg border-2 border-dashed border-(--accent) bg-raised/95 px-8 py-6 text-center shadow-(--shadow-pop)">
        <p className="text-base font-semibold text-primary">
          {t.plural("files.drop", count, { host: hostName })}
        </p>
        <p className="mono mt-1 text-xs text-secondary">→ {remoteDir}</p>
      </div>
    </div>
  );
}
