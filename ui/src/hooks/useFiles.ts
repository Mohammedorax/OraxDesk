/**
 * File-transfer state for one session (PRD/08).
 *
 * Owns the SFTP sidecar connection, both panes' listings, and the transfer
 * queue. Progress arrives on `files://event` at ~10 Hz per transfer (Rust
 * throttles it), so keeping it in React state is cheap, unlike framebuffer
 * data, which never touches React at all.
 *
 * SECURITY: `path` and `name` on a `RemoteEntry` are server-supplied. This
 * hook only ever passes them straight back to Rust, which normalises and
 * rejects traversal; it never builds a local path from them.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  filesCancel,
  filesClipboardPaths,
  filesConnect,
  filesDisconnect,
  filesDownload,
  filesList,
  filesLocalGrantRoot,
  filesLocalHome,
  filesLocalList,
  filesLocalMkdir,
  filesLocalRemove,
  filesLocalRename,
  filesMkdir,
  filesRemove,
  filesRename,
  filesUpload,
  listenFiles,
  type FilesConnectConfig,
  type FilesConnectOutcome,
  type FilesEventPayload,
  type LocalEntry,
  type RemoteEntry,
} from "../lib/tauri";
import { describeError } from "../lib/util";
import { canAutoResume, readRecovery, recoveryKey, updateRecovery, type TransferRecovery } from "../lib/transferRecovery";

export type SortKey = "name" | "size" | "date";
export type Pane = "local" | "remote";

/** A row in either pane, normalised so one renderer handles both. */
export interface PaneEntry {
  name: string;
  path: string;
  isDir: boolean;
  size: number;
  modified: number | null;
  isSymlink: boolean;
}

export interface PaneState {
  path: string;
  entries: PaneEntry[];
  loading: boolean;
  error: string | null;
  selected: string[];
  sort: SortKey;
  sortAsc: boolean;
  showHidden: boolean;
}

/** One row of the transfer queue / completed log. */
export interface Transfer {
  id: string;
  name: string;
  direction: "upload" | "download";
  total: number;
  transferred: number;
  bytesPerSec: number;
  state: "queued" | "running" | "completed" | "failed" | "cancelled" | "interrupted";
  error: string | null;
  startedAt: number;
  endedAt: number | null;
  restarted?: boolean;
  checkpointAvailable?: boolean;
  destinationConflict?: boolean;
}

type RecoveryStatus = "queueUnavailable" | "checkpointPending" | "checkpointUnavailable"
  | "downloadCheckpoint" | "uploadCheckpoint";

export type FilesConnState =
  | { state: "idle" }
  | { state: "connecting" }
  | { state: "connected"; host: string; username: string; home: string }
  | { state: "host-key-prompt"; host: string; port: number; keyType: string; fingerprint: string }
  | { state: "host-key-changed"; host: string; port: number; expected: string; actual: string }
  | { state: "error"; message: string };

export interface FilesApi {
  conn: FilesConnState;
  local: PaneState;
  remote: PaneState;
  transfers: Transfer[];
  /** Transfers waiting for a slot or moving bytes. */
  active: Transfer[];
  recoveryStatus: (rows: Transfer[]) => Map<string, RecoveryStatus>;
  hasPendingRequest: () => boolean;
  connect: (config: FilesConnectConfig, acceptHostKey?: string) => Promise<void>;
  /** Re-run the last connect, pinning the fingerprint the user just accepted. */
  acceptHostKey: (fingerprint: string) => void;
  disconnect: (keepCheckpoints?: boolean) => Promise<null>;
  suspend: () => void;
  navigate: (pane: Pane, path: string) => void;
  goUp: (pane: Pane) => void;
  refresh: (pane: Pane) => void;
  /** Open the local pane on a folder the user has just allowed. */
  loadLocal: (path: string) => Promise<void>;
  /** Let the user allow a folder the local pane may change things in. */
  allowLocal: () => Promise<void>;
  setSelection: (pane: Pane, paths: string[]) => void;
  setSort: (pane: Pane, key: SortKey) => void;
  setShowHidden: (pane: Pane, show: boolean) => void;
  upload: (localPaths: string[], remoteDir?: string) => Promise<boolean>;
  readClipboardFiles: () => Promise<string[] | null>;
  uploadFromClipboard: () => Promise<"empty" | "submitted" | "failed">;
  download: (remotePaths: string[], localDir?: string) => Promise<boolean>;
  mkdir: (pane: Pane, name: string) => Promise<void>;
  rename: (pane: Pane, from: string, newName: string) => Promise<void>;
  remove: (pane: Pane, paths: string[]) => Promise<void>;
  cancel: (transferId: string) => void;
  /** Re-issue a finished (failed) transfer. Interrupted files resume: the
   *  backend's conflict policy picks up where the byte count stopped. */
  retry: (transferId: string) => void;
  retryAs: (transferId: string, name: string) => Promise<boolean>;
  skipConflict: (transferId: string) => void;
  clearFinished: () => void;
}

const emptyPane = (sort: SortKey = "name"): PaneState => ({
  path: "",
  entries: [],
  loading: false,
  error: null,
  selected: [],
  sort,
  sortAsc: true,
  showHidden: false,
});

/** POSIX-ish parent of a path, for the ".." / Backspace action. */
export function parentDir(path: string): string {
  if (!path) return path;
  const sep = path.includes("\\") && !path.startsWith("/") ? "\\" : "/";
  const trimmed = path.length > 1 ? path.replace(/[/\\]+$/, "") : path;
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (cut < 0) return trimmed;
  if (cut === 0) return sep === "/" ? "/" : trimmed;
  return trimmed.slice(0, cut);
}

/** Join a directory with a child name using the directory's own separator. */
export function joinPath(dir: string, name: string): string {
  if (!dir) return name;
  const sep = dir.includes("\\") && !dir.startsWith("/") ? "\\" : "/";
  return dir.endsWith(sep) ? `${dir}${name}` : `${dir}${sep}${name}`;
}

/** Breadcrumb segments: [label, path] pairs, root first. */
export function breadcrumbs(path: string): Array<{ label: string; path: string }> {
  if (!path) return [];
  const win = /^[A-Za-z]:/.test(path);
  const sep = win ? "\\" : "/";
  const parts = path.split(/[/\\]+/).filter((p) => p.length > 0);
  const out: Array<{ label: string; path: string }> = [];
  let acc = win ? "" : "";
  if (!win) out.push({ label: "/", path: "/" });
  parts.forEach((part, i) => {
    acc = i === 0 && win ? part : `${acc}${sep}${part}`;
    out.push({ label: part, path: win ? acc : acc });
  });
  return out;
}

export function sortEntries(entries: PaneEntry[], key: SortKey, asc: boolean): PaneEntry[] {
  const dir = asc ? 1 : -1;
  return [...entries].sort((a, b) => {
    // Directories always lead, whatever the sort, the universal file-manager
    // convention; sorting them among files makes navigation miserable.
    if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
    switch (key) {
      case "size":
        return (a.size - b.size) * dir;
      case "date":
        return ((a.modified ?? 0) - (b.modified ?? 0)) * dir;
      default:
        return a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" }) * dir;
    }
  });
}

export function isHidden(name: string): boolean {
  return name.startsWith(".");
}

const toPaneEntry = (e: RemoteEntry | LocalEntry): PaneEntry => ({
  name: e.name,
  path: e.path,
  isDir: e.isDir,
  size: e.size,
  modified: e.modified,
  isSymlink: e.isSymlink,
});

export function useFiles(sessionId: string, enabled: boolean, boundary = false, profileId: string | null = null): FilesApi {
  const [conn, setConn] = useState<FilesConnState>({ state: "idle" });
  const [local, setLocal] = useState<PaneState>(emptyPane());
  const [remote, setRemote] = useState<PaneState>(emptyPane());
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const connected = conn.state === "connected";
  const connectedRef = useRef(false);
  const connectionVersion = useRef(0);
  /** Last config passed to `connect`, so a TOFU accept can retry it verbatim. */
  const lastConfig = useRef<FilesConnectConfig | null>(null);
  connectedRef.current = connected;

  /**
   * One listing read per pane at a time, newest wins.
   *
   * A directory read is asynchronous and a person can navigate faster than a
   * slow share answers (a local drive answers instantly, a network one does
   * not). Two reads used to land in whichever order the OS finished them, so
   * the OLDER directory could overwrite the newer one: the pane showed one
   * path above another directory's files, with no error and no loading state
   * to explain it. The generation is taken before the read and checked before
   * it is applied; the same applies to the refresh that runs when a transfer
   * settles, which can land on top of a navigation.
   */
  const localGeneration = useRef(0);
  const remoteGeneration = useRef(0);

  /**
   * Operations that must not run twice from one gesture.
   *
   * The upload button stays enabled while a picker is open and a slow link
   * keeps a queue busy, so a double click used to queue every file twice (and
   * exhaust the three-slot queue with copies), and a double click on "create
   * folder" sent two `mkdir` calls, the second failing as a raw error over a
   * folder that had just been created. Keyed by operation rather than one
   * global flag so different work can still overlap.
   */
  const inFlight = useRef(new Set<string>());
  /** How to re-issue each transfer, keyed by its id. A failed row's Retry
   *  replays the same request; the backend's resume policy continues a
   *  partial file instead of starting it over. */
  const retryArgs = useRef(
    new Map<string, { record: TransferRecovery; generation: number; key: string | null; persisted: boolean }>(),
  );
  const currentRecoveryKey = useRef<string | null>(null);
  const loadedRecoveryKeys = useRef(new Set<string>());
  const attempted = useRef(new Map<string, number>());
  const recoveryStatus = useCallback((rows: Transfer[]) => {
    const stored = new Map<string, Set<string>>();
    const statuses = new Map<string, RecoveryStatus>();
    for (const row of rows) {
      const key = retryArgs.current.get(row.id)?.key;
      if (key && !stored.has(key)) stored.set(key, new Set(readRecovery(key).map(({ id }) => id)));
      if (!key || !stored.get(key)?.has(row.id)) {
        statuses.set(row.id, "queueUnavailable");
      } else if (row.checkpointAvailable === undefined) {
        statuses.set(row.id, "checkpointPending");
      } else if (!row.checkpointAvailable) {
        statuses.set(row.id, "checkpointUnavailable");
      } else {
        statuses.set(row.id, row.direction === "download" ? "downloadCheckpoint" : "uploadCheckpoint");
      }
    }
    return statuses;
  }, []);
  const remember = useCallback((
    id: string, path: string, dir: string, direction: Transfer["direction"],
    resumeId: string | undefined, generation: number, key: string | null, retryId?: string,
    destinationName?: string,
  ): void => {
    const record = { id, path, dir, direction, resumeId: resumeId ?? id, savedAt: Date.now(), destinationName };
    retryArgs.current.set(id, { record, generation, key, persisted: key !== null });
    if (key) updateRecovery(key, retryId, record);
    if (retryId) {
      retryArgs.current.delete(retryId);
      attempted.current.delete(retryId);
    }
  }, []);
  const claim = (op: string): boolean => {
    if (inFlight.current.has(op)) return false;
    inFlight.current.add(op);
    return true;
  };
  const release = (op: string): void => {
    inFlight.current.delete(op);
  };

  // --------------------------------------------------------------- events

  const listenEnabled = enabled || boundary;
  useEffect(() => {
    if (!listenEnabled) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    // Progress is a snapshot. Batch concurrent transfers without delaying
    // completion, interruption, conflict, or checkpoint events.
    const pending = new Map<string, FilesEventPayload>();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const flush = (event?: FilesEventPayload) => {
      clearTimeout(timer);
      timer = undefined;
      const batch = [...pending.values()];
      pending.clear();
      if (event) batch.push(event);
      setTransfers(prev => batch.reduce(applyEvent, prev));
    };
    void listenFiles((ev: FilesEventPayload) => {
      if (cancelled) return;
      if (ev.sessionId && ev.sessionId !== sessionId) return;
      if (ev.type !== "progress") return flush(ev);
      pending.set(ev.id, ev);
      timer ??= setTimeout(flush, 32);
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      clearTimeout(timer);
      unlisten?.();
    };
  }, [listenEnabled, sessionId]);

  // A finished transfer changes the remote (or local) directory: refresh the
  // affected pane once things go quiet rather than on every event.
  const settledCount = transfers.filter((t) => !isActiveTransfer(t)).length;
  const runningCount = transfers.length - settledCount;

  // ------------------------------------------------------------- listings

  /**
   * Let the user allow a folder the local pane may change things in.
   *
   * The dialog is the NATIVE one and it is opened by the backend, so the
   * folder that comes back is one the user clicked and not one the webview
   * named. The pane then opens in it, because a folder the user has just
   * allowed is the folder they are working in.
   *
   * Without it the pane could only change things in the home directory, and a
   * second drive would be out of reach.
   */
  const loadLocal = useCallback(async (path: string): Promise<void> => {
    const generation = ++localGeneration.current;
    setLocal((p) => ({ ...p, loading: true, error: null }));
    try {
      const entries = await filesLocalList(path || null);
      if (generation !== localGeneration.current) return;
      setLocal((p) => ({
        ...p,
        path: path || p.path,
        entries: entries.map(toPaneEntry),
        loading: false,
        error: null,
        selected: [],
      }));
    } catch (err) {
      if (generation !== localGeneration.current) return;
      setLocal((p) => ({ ...p, loading: false, error: describe(err) }));
    }
  }, []);

  /**
   * Let the user allow a folder the local pane may change things in.
   *
   * The dialog is the NATIVE one and it is opened by the backend, so the
   * folder that comes back is one the user clicked and not one the webview
   * named. The pane then opens in it, because a folder the user has just
   * allowed is the folder they are working in.
   *
   * Without it the pane could only change things in the home directory, and a
   * second drive would be out of reach.
   */
  const allowLocal = useCallback(async (): Promise<void> => {
    try {
      const dir = await filesLocalGrantRoot();
      if (dir) await loadLocal(dir);
    } catch (err) {
      setLocal((p) => ({ ...p, error: describe(err) }));
    }
  }, [loadLocal]);

  const loadRemote = useCallback(
    async (path: string): Promise<void> => {
      if (!connectedRef.current) return;
      const generation = ++remoteGeneration.current;
      setRemote((p) => ({ ...p, loading: true, error: null }));
      try {
        const entries = await filesList(sessionId, path);
        if (generation !== remoteGeneration.current) return;
        setRemote((p) => ({
          ...p,
          path,
          entries: entries.map(toPaneEntry),
          loading: false,
          error: null,
          selected: [],
        }));
      } catch (err) {
        if (generation !== remoteGeneration.current) return;
        setRemote((p) => ({ ...p, loading: false, error: describe(err) }));
      }
    },
    [sessionId],
  );

  // Open the local pane at $HOME as soon as the panel is used.
  useEffect(() => {
    if (!enabled || local.path) return;
    void (async () => {
      const home = await filesLocalHome();
      await loadLocal(home);
    })();
  }, [enabled, local.path, loadLocal]);

  // ------------------------------------------------------------- connect

  const connect = useCallback(
    async (config: FilesConnectConfig, acceptHostKey?: string): Promise<void> => {
      lastConfig.current = config;
      const version = ++connectionVersion.current;
      setConn({ state: "connecting" });
      try {
        const outcome: FilesConnectOutcome = await filesConnect(sessionId, config, acceptHostKey);
        if (version !== connectionVersion.current) return;
        switch (outcome.status) {
          case "connected":
            currentRecoveryKey.current = boundary && profileId && outcome.peer
              ? recoveryKey(profileId, outcome.peer) : null;
            if (currentRecoveryKey.current && !loadedRecoveryKeys.current.has(currentRecoveryKey.current)) {
              const key = currentRecoveryKey.current;
              loadedRecoveryKeys.current.add(key);
              const recovered = readRecovery(key).filter((record) => !retryArgs.current.has(record.id));
              for (const record of recovered) {
                retryArgs.current.set(record.id, { record, generation: version, key, persisted: true });
              }
              setTransfers((previous) => {
                const ids = new Set(previous.map((row) => row.id));
                return [...previous, ...recovered.filter((record) => !ids.has(record.id)).map(recoverTransfer)];
              });
            }
            connectedRef.current = true;
            setConn({
              state: "connected",
              host: outcome.host,
              username: outcome.username,
              home: outcome.home,
            });
            await loadRemote(config.defaultRemoteDir || outcome.home);
            break;
          case "host-key-prompt":
            setConn({
              state: "host-key-prompt",
              host: outcome.host,
              port: outcome.port,
              keyType: outcome.keyType,
              fingerprint: outcome.fingerprint,
            });
            break;
          case "host-key-changed":
            setConn({
              state: "host-key-changed",
              host: outcome.host,
              port: outcome.port,
              expected: outcome.expected,
              actual: outcome.actual,
            });
            break;
        }
      } catch (err) {
        if (version !== connectionVersion.current) return;
        setConn({ state: "error", message: describe(err) });
      }
    },
    [sessionId, loadRemote, profileId, boundary],
  );

  const acceptHostKey = useCallback(
    (fingerprint: string): void => {
      const config = lastConfig.current;
      if (config) void connect(config, fingerprint);
    },
    [connect],
  );

  const suspend = useCallback((): void => {
    connectionVersion.current += 1;
    remoteGeneration.current += 1;
    connectedRef.current = false;
    setConn({ state: "idle" });
    setRemote(emptyPane());
  }, []);

  const disconnect = useCallback((keepCheckpoints = false): Promise<null> => {
    if (!keepCheckpoints) {
      for (const saved of retryArgs.current.values()) {
        if (saved.key) updateRecovery(saved.key, saved.record.id);
        saved.persisted = false;
      }
    }
    suspend();
    setTransfers((prev) => prev.map((transfer) => isActiveTransfer(transfer) || transfer.state === "interrupted"
      ? { ...transfer, state: "cancelled", endedAt: Date.now() }
      : transfer));
    return filesDisconnect(sessionId, keepCheckpoints);
  }, [sessionId, suspend]);

  // ------------------------------------------------------------- actions

  const refresh = useCallback(
    (pane: Pane): void => {
      if (pane === "local") void loadLocal(local.path);
      else void loadRemote(remote.path);
    },
    [loadLocal, loadRemote, local.path, remote.path],
  );

  // Refresh once every transfer has settled, so the destination pane shows
  // what actually landed.
  const prevRunning = useRef(0);
  useEffect(() => {
    if (prevRunning.current > 0 && runningCount === 0) {
      if (local.path) void loadLocal(local.path);
      if (remote.path) void loadRemote(remote.path);
    }
    prevRunning.current = runningCount;
  }, [runningCount, local.path, remote.path, loadLocal, loadRemote]);

  const navigate = useCallback(
    (pane: Pane, path: string): void => {
      if (pane === "local") void loadLocal(path);
      else void loadRemote(path);
    },
    [loadLocal, loadRemote],
  );

  const goUp = useCallback(
    (pane: Pane): void => {
      const current = pane === "local" ? local.path : remote.path;
      const up = parentDir(current);
      if (up && up !== current) navigate(pane, up);
    },
    [local.path, remote.path, navigate],
  );

  const setSelection = useCallback((pane: Pane, paths: string[]): void => {
    const update = (p: PaneState): PaneState => ({ ...p, selected: paths });
    if (pane === "local") setLocal(update);
    else setRemote(update);
  }, []);

  const setSort = useCallback((pane: Pane, key: SortKey): void => {
    const update = (p: PaneState): PaneState =>
      p.sort === key ? { ...p, sortAsc: !p.sortAsc } : { ...p, sort: key, sortAsc: true };
    if (pane === "local") setLocal(update);
    else setRemote(update);
  }, []);

  const setShowHidden = useCallback((pane: Pane, show: boolean): void => {
    const update = (p: PaneState): PaneState => ({ ...p, showHidden: show });
    if (pane === "local") setLocal(update);
    else setRemote(update);
  }, []);

  const upload = useCallback(
    async (localPaths: string[], remoteDir?: string, retryId?: string, newName?: string): Promise<boolean> => {
      const dir = remoteDir || remote.path;
      if (!connectedRef.current || localPaths.length === 0 || !dir) return false;
      if (!claim("upload")) return false;
      const version = connectionVersion.current;
      const key = currentRecoveryKey.current;
      try {
        const saved = boundary && retryId ? retryArgs.current.get(retryId)?.record : undefined;
        const destinationName = newName ?? saved?.destinationName;
        const resumeId = newName === undefined ? saved?.resumeId : undefined;
        const ids = await filesUpload(sessionId, localPaths, dir, resumeId, destinationName);
        ids.forEach((id, index) => {
          // The shell returns one id per requested path, in request order. A
          // row's Retry must replay only that row, not the whole batch.
          remember(id, localPaths[index], dir, "upload", resumeId, version, key, boundary ? retryId : undefined,
            destinationName);
        });
        const replaced = boundary && retryId && ids.length > 0;
        setTransfers((prev) => recordQueuedTransfers(
          replaced ? prev.filter((row) => row.id !== retryId) : prev,
          ids, destinationName ? [destinationName] : localPaths, "upload",
          boundary || (connectedRef.current && version === connectionVersion.current),
        ));
        return ids.length > 0;
      } catch (err) {
        setRemote((p) => ({ ...p, error: describe(err) }));
        return false;
      } finally {
        release("upload");
      }
    },
    [sessionId, remote.path, boundary, remember],
  );

  const readClipboardFiles = useCallback(async (): Promise<string[] | null> => {
    if (!connectedRef.current) return null;
    const version = connectionVersion.current;
    try {
      const paths = await filesClipboardPaths(sessionId);
      return connectedRef.current && version === connectionVersion.current ? paths : null;
    } catch (err) {
      if (connectedRef.current && version === connectionVersion.current) {
        setRemote((pane) => ({ ...pane, error: describe(err) }));
      }
      return null;
    }
  }, [sessionId]);

  const uploadFromClipboard = useCallback(async (): Promise<"empty" | "submitted" | "failed"> => {
    if (!remote.path) return "failed";
    const paths = await readClipboardFiles();
    if (paths === null) return "failed";
    if (paths.length === 0) return "empty";
    return await upload(paths) ? "submitted" : "failed";
  }, [readClipboardFiles, remote.path, upload]);

  const download = useCallback(
    async (remotePaths: string[], localDir?: string, retryId?: string, newName?: string): Promise<boolean> => {
      const dir = localDir || local.path;
      if (!connectedRef.current || remotePaths.length === 0 || !dir) return false;
      if (!claim("download")) return false;
      const version = connectionVersion.current;
      const key = currentRecoveryKey.current;
      try {
        const saved = boundary && retryId ? retryArgs.current.get(retryId)?.record : undefined;
        const destinationName = newName ?? saved?.destinationName;
        const resumeId = newName === undefined ? saved?.resumeId : undefined;
        const ids = await filesDownload(sessionId, remotePaths, dir, resumeId, destinationName);
        ids.forEach((id, index) => {
          // One backend id per path; retrying a failed row must not restart
          // every other file that shared the original request.
          remember(id, remotePaths[index], dir, "download", resumeId, version, key, boundary ? retryId : undefined,
            destinationName);
        });
        const replaced = boundary && retryId && ids.length > 0;
        setTransfers((prev) => recordQueuedTransfers(
          replaced ? prev.filter((row) => row.id !== retryId) : prev,
          ids, destinationName ? [destinationName] : remotePaths, "download",
          boundary || (connectedRef.current && version === connectionVersion.current),
        ));
        return ids.length > 0;
      } catch (err) {
        setLocal((p) => ({ ...p, error: describe(err) }));
        return false;
      } finally {
        release("download");
      }
    },
    [sessionId, local.path, boundary, remember],
  );

  const mkdir = useCallback(
    async (pane: Pane, name: string): Promise<void> => {
      const dir = pane === "local" ? local.path : remote.path;
      const target = joinPath(dir, name);
      if (!claim(`mkdir:${pane}`)) return;
      try {
        if (pane === "local") {
          await filesLocalMkdir(target);
          await loadLocal(dir);
        } else {
          await filesMkdir(sessionId, target);
          await loadRemote(dir);
        }
      } catch (err) {
        const update = (p: PaneState): PaneState => ({ ...p, error: describe(err) });
        if (pane === "local") setLocal(update);
        else setRemote(update);
      } finally {
        release(`mkdir:${pane}`);
      }
    },
    [sessionId, local.path, remote.path, loadLocal, loadRemote],
  );

  const rename = useCallback(
    async (pane: Pane, from: string, newName: string): Promise<void> => {
      const dir = parentDir(from);
      const to = joinPath(dir, newName);
      if (to === from) return;
      if (!claim(`rename:${pane}`)) return;
      try {
        if (pane === "local") {
          await filesLocalRename(from, to);
          await loadLocal(local.path);
        } else {
          await filesRename(sessionId, from, to);
          await loadRemote(remote.path);
        }
      } catch (err) {
        const update = (p: PaneState): PaneState => ({ ...p, error: describe(err) });
        if (pane === "local") setLocal(update);
        else setRemote(update);
      } finally {
        release(`rename:${pane}`);
      }
    },
    [sessionId, local.path, remote.path, loadLocal, loadRemote],
  );

  const remove = useCallback(
    async (pane: Pane, paths: string[]): Promise<void> => {
      if (paths.length === 0) return;
      if (!claim(`remove:${pane}`)) return;
      try {
        for (const path of paths) {
          if (pane === "local") await filesLocalRemove(path, true);
          else await filesRemove(sessionId, path, true);
        }
        if (pane === "local") await loadLocal(local.path);
        else await loadRemote(remote.path);
      } catch (err) {
        const update = (p: PaneState): PaneState => ({ ...p, error: describe(err) });
        if (pane === "local") setLocal(update);
        else setRemote(update);
      } finally {
        release(`remove:${pane}`);
      }
    },
    [sessionId, local.path, remote.path, loadLocal, loadRemote],
  );

  const cancel = useCallback(
    (transferId: string): void => {
      const saved = retryArgs.current.get(transferId);
      if (saved?.key) updateRecovery(saved.key, transferId);
      if (saved) saved.persisted = false;
      void filesCancel(sessionId, transferId);
    },
    [sessionId],
  );

  const retry = useCallback(
    (transferId: string): void => {
      const saved = retryArgs.current.get(transferId);
      if (!saved || (saved.key && saved.key !== currentRecoveryKey.current)) return;
      const args = saved.record;
      if (args.direction === "upload") void upload([args.path], args.dir, transferId);
      else void download([args.path], args.dir, transferId);
    },
    [upload, download],
  );

  const retryAs = useCallback(async (id: string, name: string): Promise<boolean> => {
    const saved = retryArgs.current.get(id);
    if (!boundary || !saved || (saved.key && saved.key !== currentRecoveryKey.current)) return false;
    const transfer = saved.record.direction === "upload" ? upload : download;
    return transfer([saved.record.path], saved.record.dir, id, name);
  }, [boundary, download, upload]);

  const skipConflict = useCallback((id: string): void => {
    const saved = retryArgs.current.get(id);
    if (saved?.key) updateRecovery(saved.key, id);
    retryArgs.current.delete(id);
    attempted.current.delete(id);
    setTransfers((prev) => prev.filter((row) => row.id !== id || !row.destinationConflict));
  }, []);

  useEffect(() => {
    for (const row of transfers) {
      const saved = retryArgs.current.get(row.id);
      if (!saved?.key || !saved.persisted) continue;
      if (row.state === "completed" || row.state === "failed") {
        updateRecovery(saved.key, row.id);
        saved.persisted = false;
      } else if (isActiveTransfer(row) && Date.now() - saved.record.savedAt > 60_000) {
        saved.record.savedAt = Date.now();
        updateRecovery(saved.key, undefined, saved.record);
      }
    }
  }, [transfers]);

  useEffect(() => {
    if (!boundary || !connected || !enabled) return;
    const generation = connectionVersion.current;
    for (const row of transfers) {
      const saved = retryArgs.current.get(row.id);
      if (!saved || !canAutoResume(row.state === "interrupted", saved.generation, generation,
        attempted.current.get(row.id), inFlight.current.has(saved.record.direction),
        !saved.key || saved.key === currentRecoveryKey.current)) continue;
      attempted.current.set(row.id, generation);
      retry(row.id);
    }
  }, [boundary, connected, enabled, transfers, retry, local.error, remote.error]);

  const clearFinished = useCallback((): void => {
    const waitingForIds = inFlight.current.has("upload") || inFlight.current.has("download");
    setTransfers((prev) => prev.filter((t) => isActiveTransfer(t) || t.state === "interrupted" || (waitingForIds && !t.name)));
  }, []);

  const active = useMemo(() => transfers.filter((transfer) => transfer.name && isActiveTransfer(transfer)), [transfers]);

  return {
    conn,
    local,
    remote,
    transfers: transfers.filter((transfer) => transfer.name),
    active,
    hasPendingRequest: () => inFlight.current.has("upload") || inFlight.current.has("download"),
    connect,
    acceptHostKey,
    disconnect,
    suspend,
    navigate,
    goUp,
    refresh,
    loadLocal,
    allowLocal,
    setSelection,
    setSort,
    setShowHidden,
    upload,
    readClipboardFiles,
    uploadFromClipboard,
    download,
    mkdir,
    rename,
    remove,
    cancel,
    retry,
    retryAs,
    skipConflict,
    recoveryStatus,
    clearFinished,
  };
}

/** Reduce one `files://event` into the queue. Exported for tests. */
export function isActiveTransfer(transfer: Transfer): boolean {
  return transfer.state === "queued" || transfer.state === "running";
}

function emptyTransfer(id: string): Transfer {
  return {
    id, name: "", direction: "upload", total: 0, transferred: 0, bytesPerSec: 0,
    state: "queued", error: null, startedAt: Date.now(), endedAt: null,
  };
}

function recoverTransfer(record: TransferRecovery): Transfer {
  return {
    ...emptyTransfer(record.id),
    direction: record.direction,
    name: record.destinationName ?? (record.path.split(/[/\\]/).filter(Boolean).at(-1) ?? record.path),
    state: "interrupted",
  };
}

export function recordQueuedTransfers(
  previous: Transfer[], ids: string[], paths: string[], direction: Transfer["direction"], connected = true,
): Transfer[] {
  const byId = new Map(previous.map((row) => [row.id, row]));
  const added = ids.map((id, index): Transfer => {
    const row = byId.get(id) ?? emptyTransfer(id);
    const path = paths[index] ?? "";
    const name = path.split(/[/\\\\]/).filter(Boolean).at(-1) ?? "";
    const result: Transfer = { ...row, name: row.name || name, direction };
    if (!connected && isActiveTransfer(result)) {
      return { ...result, state: "cancelled", endedAt: Date.now() };
    }
    return result;
  });
  const accepted = new Set(ids);
  return [...added, ...previous.filter((row) => !accepted.has(row.id))];
}

export function applyEvent(prev: Transfer[], ev: FilesEventPayload): Transfer[] {
  const index = prev.findIndex((row) => row.id === ev.id);
  const existing = prev[index];
  const row = existing ?? emptyTransfer(ev.id);
  // An older started/progress event must not reopen a settled row.
  if (!isActiveTransfer(row) && (ev.type === "started" || ev.type === "progress")) return prev;
  let next: Transfer;
  switch (ev.type) {
    case "started":
      next = { ...row, name: ev.name, direction: ev.direction, total: ev.total, state: "running" };
      break;
    case "progress":
      if (existing && row.state === "running" && row.transferred === ev.transferred &&
          row.total === ev.total && row.bytesPerSec === ev.bytesPerSec) return prev;
      next = { ...row, transferred: ev.transferred, total: ev.total, bytesPerSec: ev.bytesPerSec, state: "running" };
      break;
    case "completed":
      next = { ...row, state: "completed", transferred: row.total, endedAt: Date.now() };
      break;
    case "failed":
      next = { ...row, state: "failed", error: ev.error, endedAt: Date.now() };
      break;
    case "destination-conflict":
      next = { ...row, name: ev.name, direction: ev.direction, state: "failed", destinationConflict: true, endedAt: Date.now() };
      break;
    case "interrupted":
      next = { ...row, state: "interrupted", error: ev.error, endedAt: Date.now() };
      break;
    case "restarted":
      next = { ...row, restarted: true };
      break;
    case "checkpoint":
      next = { ...row, checkpointAvailable: ev.available };
      break;
    case "cancelled":
      next = { ...row, state: "cancelled", endedAt: Date.now() };
      break;
    default:
      return prev;
  }
  if (!existing) return [next, ...prev];
  const updated = prev.slice();
  updated[index] = next;
  return updated;
}

function describe(err: unknown): string {
  return describeError(err);
}
