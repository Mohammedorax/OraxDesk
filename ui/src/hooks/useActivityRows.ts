import { useEffect, useMemo, useState } from "react";
import { useI18n } from "../lib/i18n";
import { inTauri, mustInvoke } from "../lib/tauri";
import { isProtocolKind, protocolLabel, protocolShortName, type HistoryEntry, type HostProfile } from "../lib/types";
import { useHosts } from "../state/HostsContext";
import { useSupportActivity, type SupportSession } from "../state/SessionsContext";
import { useTabs } from "../state/TabsContext";
import { elapsedLabel } from "../lib/supportHealth";
import { combineHistory } from "../state/sessionArchive";

export interface ActivityRow {
  key: string;
  name: string;
  protocol: string;
  group: string | null;
  status: string;
  tone: "neutral" | "success" | "warning" | "danger";
  time: string;
  startedAt: number | null;
  duration: string;
  route: string;
  source: string;
  host: HostProfile | null;
  live: boolean;
  focus: (() => void) | null;
}

const en = {
  open: "Open", idle: "Idle", connecting: "Connecting", resolving: "Resolving address",
  authenticating: "Authenticating", negotiating: "Negotiating", connected: "Connected",
  reconnecting: "Reconnecting", disconnected: "Disconnected", failed: "Failed",
  interrupted: "Interrupted", established: "Connected · ended", ended: "Ended", stored: "Recorded",
  direct: "Direct", relay: "Relay", unknown: "Unavailable", adHoc: "One-time session",
  missing: "Device unavailable", observed: "This window", saved: "Saved history",
};
const ar: Record<keyof typeof en, string> = {
  open: "مفتوحة", idle: "خاملة", connecting: "جارٍ الاتصال", resolving: "جارٍ تحديد العنوان",
  authenticating: "جارٍ التحقق من الهوية", negotiating: "جارٍ التفاوض", connected: "متصل",
  reconnecting: "جارٍ إعادة الاتصال", disconnected: "غير متصل", failed: "فشل الاتصال",
  interrupted: "انقطع الاتصال", established: "تم الاتصال وانتهت الجلسة", ended: "انتهت", stored: "مسجّلة",
  direct: "مباشر", relay: "عبر وسيط", unknown: "غير متاح", adHoc: "جلسة لمرة واحدة",
  missing: "الجهاز غير متاح", observed: "هذه النافذة", saved: "السجل المحفوظ",
};

// The stored schema has no outcome or session id. Retain the actual recorded
// fields only. Never infer a failure from arbitrary server-provided prose.
function fromHistory(entry: HistoryEntry): SupportSession {
  return {
    sessionId: String(entry.id), profileId: entry.hostId, state: "stored",
    connectedAt: entry.connectedAt * 1000, startedAt: null, endedAt: null,
    protocol: isProtocolKind(entry.protocol) ? entry.protocol : null,
    durationS: entry.durationS, route: null, established: false, failed: false,
  };
}

export function useActivityRows(mode: "dashboard" | "active" | "history") {
  const { t, lang } = useI18n();
  const labels = lang === "ar" ? ar : en;
  const { hosts, groups } = useHosts();
  const { live, recent, status, restored, clearRecent, retry: retryRegistry } = useSupportActivity();
  const { sessions, selectSession } = useTabs();
  const [attempt, setAttempt] = useState(0);
  const [stored, setStored] = useState<SupportSession[]>([]);
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState(false);
  const includeStored = mode !== "active" && inTauri();

  useEffect(() => {
    if (!includeStored) return;
    let cancelled = false;
    setLoading(true);
    setFailed(false);
    void mustInvoke<HistoryEntry[]>("list_history", { hostId: null, limit: 100 }, 8000)
      .then(entries => {
        if (cancelled) return;
        if (!Array.isArray(entries)) throw new Error("Invalid history response");
        setStored(entries.slice(0, 100).filter(row => row && Number.isSafeInteger(row.id)
          && Number.isSafeInteger(row.connectedAt) && typeof row.hostId === "string").map(fromHistory));
      })
      .catch(() => { if (!cancelled) setFailed(true); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [attempt, includeStored]);

  const devices = useMemo(() => new Map(hosts.map(h => [h.id, h])), [hosts]);
  const names = useMemo(() => new Map(groups.map(g => [g.id, g.name])), [groups]);
  const time = useMemo(() => new Intl.DateTimeFormat(lang, { dateStyle: "medium", timeStyle: "short" }), [lang]);
  const rows = useMemo(() => {
    const items = mode === "active" ? live : combineHistory(recent, includeStored ? stored : []);
    const visible = mode === "dashboard" ? [...live, ...items].slice(0, 5) : items;
    return visible.map((s): ActivityRow => {
      const active = s.state !== "stored" && s.endedAt === null;
      const tab = active ? sessions[s.sessionId] : null;
      const host = s.profileId ? devices.get(s.profileId) ?? null : null;
      const at = s.startedAt ?? s.connectedAt;
      const status = labels[s.state as keyof typeof labels] ?? labels.unknown;
      return {
        key: [s.state === "stored" ? "saved" : "window", s.sessionId, s.startedAt, s.endedAt].join("/"),
        name: host?.friendlyName ?? tab?.title ?? (s.profileId ? labels.missing : labels.adHoc),
        protocol: s.protocol === "boundary" ? protocolShortName(s.protocol, t)
          : s.protocol ? protocolLabel(s.protocol) : "—",
        group: host?.groupId ? names.get(host.groupId) ?? null : null,
        status, tone: s.failed ? "danger" : s.state === "interrupted" || s.state === "reconnecting"
          ? "warning" : s.state === "connected" || s.state === "established" ? "success" : "neutral",
        time: at !== null && Number.isFinite(new Date(at).getTime()) ? time.format(at) : "—",
        startedAt: s.startedAt,
        duration: s.durationS !== null && Number.isSafeInteger(s.durationS) && s.durationS >= 0
          ? elapsedLabel(s.durationS * 1000) : "—",
        route: s.route ? labels[s.route] : labels.unknown,
        source: s.state === "stored" || restored.has(s) ? labels.saved : labels.observed,
        // Reconnect via the saved profile only when its transport still matches.
        host: host && host.protocol === s.protocol ? host : null, live: active,
        focus: tab ? () => selectSession(s.sessionId) : null,
      };
    });
  }, [mode, live, recent, restored, stored, includeStored, sessions, devices, names, labels, t, time, selectSession]);
  const registryError = mode !== "history" && status === "error";
  return {
    rows,
    clearRecent: recent.length ? clearRecent : null,
    loading: (includeStored && loading) || (mode !== "history" && status === "loading"),
    failed: (includeStored && failed) || registryError,
    retry: () => {
      if (registryError) retryRegistry();
      if (includeStored && failed) setAttempt(n => n + 1);
    },
  };
}
