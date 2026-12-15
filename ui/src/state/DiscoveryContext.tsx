import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import type { DiscoveredHost, DiscoveryEventPayload, ScanProgress } from "../lib/types";
import { inTauri, mustInvoke, safeListen } from "../lib/tauri";
import { MOCK_DISCOVERED, useMockData } from "../lib/mock";
import { tNow } from "../lib/i18n";

interface DiscoveryContextValue {
  discovered: DiscoveredHost[];
  scan: ScanProgress;
  startBrowse: () => void;
  startScan: () => Promise<void>;
}

const DiscoveryContext = createContext<DiscoveryContextValue | null>(null);

export function DiscoveryProvider({ children }: { children: ReactNode }): ReactNode {
  const mock = useMockData();
  const [discovered, setDiscovered] = useState<DiscoveredHost[]>([]);
  const [scan, setScan] = useState<ScanProgress>({ running: false, done: 0, total: 0 });
  const [browseRequested, setBrowseRequested] = useState(false);

  useEffect(() => {
    if (mock) {
      setDiscovered(MOCK_DISCOVERED);
      return;
    }
    if (!inTauri()) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void safeListen<DiscoveryEventPayload>("discovery://event", (ev) => {
      if (!ev || typeof ev !== "object") return;
      switch (ev.type) {
        case "found":
        case "updated":
          setDiscovered((prev) => {
            const i = prev.findIndex((d) => d.id === ev.host.id);
            if (i >= 0) {
              const next = prev.slice();
              next[i] = ev.host;
              return next;
            }
            return [...prev, ev.host];
          });
          break;
        case "lost":
          setDiscovered((prev) => prev.filter((d) => d.id !== ev.id));
          break;
        case "scan-progress":
          setScan({ running: true, done: ev.done, total: ev.total });
          break;
        case "scan-complete":
          setScan((s) => ({ ...s, running: false }));
          break;
        default:
          break;
      }
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [mock]);

  // Browsing opens an mDNS listener. The outgoing connect form does not
  // need it, so start only when the person opens Nearby.
  useEffect(() => {
    if (!browseRequested || mock || !inTauri()) return;
    let active = true;
    const started = mustInvoke("start_discovery");
    void started.catch(() => { if (active) setBrowseRequested(false); });
    return () => {
      active = false;
      // Do not let a late start outlive the window that requested it.
      void started.then(() => mustInvoke("stop_discovery")).catch(() => undefined);
    };
  }, [browseRequested, mock]);

  const startBrowse = useCallback(() => setBrowseRequested(true), []);

  const startScan = useCallback(async (): Promise<void> => {
    if (mock) {
      setScan({ running: true, done: 0, total: 100 });
      let done = 0;
      const iv = window.setInterval(() => {
        done += 10;
        setScan({ running: done < 100, done, total: 100 });
        if (done >= 100) window.clearInterval(iv);
      }, 200);
      return;
    }
    setScan({ running: true, done: 0, total: 0 });
    try {
      await mustInvoke("scan_network");
    } catch {
      // The scan is driven entirely by `discovery://event`, so a command that
      // fails leaves no events to finish it and the button would read
      // "Scanning…" for the rest of the session. Say it failed and stop.
      setScan({ running: false, done: 0, total: 0 });
      throw new Error(tNow()("error.scanStartFailed"));
    }
  }, [mock]);

  const value = useMemo(
    () => ({ discovered, scan, startBrowse, startScan }),
    [discovered, scan, startBrowse, startScan],
  );
  return <DiscoveryContext.Provider value={value}>{children}</DiscoveryContext.Provider>;
}

export function useDiscovery(): DiscoveryContextValue {
  const ctx = useContext(DiscoveryContext);
  if (!ctx) throw new Error("useDiscovery outside DiscoveryProvider");
  return ctx;
}
