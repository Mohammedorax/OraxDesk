import { useEffect, useRef, useState } from "react";
import { useActivityRows } from "../hooks/useActivityRows";
import { useI18n } from "../lib/i18n";
import type { HostProfile } from "../lib/types";
import { Dialog } from "./primitives";
import { IconArrowRight, IconClock, IconInfo } from "./icons";
import { SessionClock } from "./SessionClock";
import { useTransferSummary } from "../state/SessionsContext";

const en = {
  dashboard: "Recent sessions", active: "Active sessions", history: "Session history",
  all: "See all", device: "Device", status: "Status", protocol: "Protocol", route: "Path",
  time: "Start", duration: "Duration", source: "Source", details: "Session details",
  focus: "Resume", action: "Actions", loading: "Loading sessions…",
  failure: "Couldn’t load all sessions. Try again.",
  empty: "No recent sessions yet.", inactive: "No active sessions.",
  clear: "Clear local history",
  clearHint: "Remove the recent sessions observed by this app on this device? This does not remove saved devices or records in the imported database.",
  retention: "Up to 100 recent sessions for saved devices are kept locally for 30 days.",
  cannotClear: "Local storage could not be cleared. Try again.",
  transferring: "Transfers in progress", issues: "Recently failed or interrupted",
};

const ar: Record<keyof typeof en, string> = {
  dashboard: "الجلسات الأخيرة", active: "الجلسات النشطة", history: "سجل الجلسات",
  all: "عرض الكل", device: "الجهاز", status: "الحالة", protocol: "البروتوكول", route: "المسار",
  time: "البداية", duration: "المدة", source: "المصدر", details: "تفاصيل الجلسة",
  focus: "متابعة", action: "إجراءات", loading: "جارٍ تحميل الجلسات…",
  failure: "تعذّر تحميل جميع الجلسات. أعد المحاولة.",
  empty: "لا توجد جلسات حديثة بعد.", inactive: "لا توجد جلسات نشطة.",
  clear: "مسح السجل المحلي",
  clearHint: "هل تريد مسح الجلسات الأخيرة التي سجّلها التطبيق على هذا الجهاز؟ ستبقى الأجهزة المحفوظة وسجلات قاعدة البيانات المستوردة.",
  retention: "يحتفظ التطبيق محليًا بآخر 100 جلسة للأجهزة المحفوظة لمدة 30 يومًا كحد أقصى.",
  cannotClear: "تعذّر مسح السجل المحلي. أعد المحاولة.",
  transferring: "عمليات نقل جارية", issues: "عمليات فشلت أو توقفت مؤخرًا",
};

const colors = {
  success: "text-success", danger: "text-danger", warning: "text-warning", neutral: "text-secondary",
};

/** The narrow table hides duration and the library can stay mounted behind
 * a viewer. Only run a live clock while its particular cell is on screen. */
function ActivityDuration({ startedAt, duration, title }: { startedAt: number | null; duration: string; title: string }) {
  const cell = useRef<HTMLSpanElement>(null);
  const [since, setSince] = useState<number | null>(null);
  useEffect(() => {
    if (startedAt === null || !cell.current || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => {
      setSince(entry.isIntersecting ? performance.now() - (Date.now() - startedAt) : null);
    });
    observer.observe(cell.current);
    return () => observer.disconnect();
  }, [startedAt]);
  return (
    <span ref={cell}>
      {since === null || startedAt === null ? <bdi dir="ltr">{duration}</bdi> : <SessionClock since={since} title={title} />}
    </span>
  );
}

export function SupportActivity({ mode, onConnect, onNavigate, onQuickConnect }: {
  mode: "dashboard" | "active" | "history";
  onConnect: (h: HostProfile) => void;
  onQuickConnect: () => void;
  onNavigate: (kind: "active" | "history" | "all") => void;
}) {
  const { t, lang } = useI18n();
  const l = lang === "ar" ? ar : en;
  const { rows, loading, failed, retry, clearRecent } = useActivityRows(mode);
  const transfers = useTransferSummary();
  const [confirmClear, setConfirmClear] = useState(false);
  const [clearFailed, setClearFailed] = useState(false);
  const [detailKey, setDetailKey] = useState<string | null>(null);
  const detail = rows.find(row => row.key === detailKey);
  const dashboard = mode === "dashboard";
  return (
    <section className="@container pb-2" aria-label={l[mode]}>
      {dashboard ? (
        <div className="mb-3 flex items-center justify-between gap-2">
          <h2 className="text-lg font-semibold text-primary">{l[mode]}</h2>
          <button type="button" className="inline-flex items-center gap-1 text-sm font-medium text-accent"
            onClick={() => onNavigate("history")}>
            {l.all}<IconArrowRight size={15} className="rtl:rotate-180" />
          </button>
        </div>
      ) : (
        <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
          <div>
            <h1 className="text-2xl font-semibold text-primary">{l[mode]}</h1>
            {mode === "history" && <p className="mt-1 text-xs text-secondary">{l.retention}</p>}
          </div>
          {mode === "history" && clearRecent && (
            <button type="button" className="btn-secondary" onClick={() => {
              setClearFailed(false);
              setConfirmClear(true);
            }}>{l.clear}</button>
          )}
        </div>
      )}
      {confirmClear && clearRecent && (
        <Dialog title={l.clear} width={420} onClose={() => setConfirmClear(false)}>
          <p className="text-sm text-secondary">{l.clearHint}</p>
          {clearFailed && <p role="alert" className="mt-2 text-sm text-danger">{l.cannotClear}</p>}
          <div className="mt-5 flex justify-end gap-2">
            <button type="button" className="btn-secondary" onClick={() => setConfirmClear(false)}>{t("support.cancel")}</button>
            <button type="button" className="btn-danger" onClick={() => {
              if (clearRecent()) setConfirmClear(false);
              else setClearFailed(true);
            }}>{l.clear}</button>
          </div>
        </Dialog>
      )}
      {mode !== "history" && (transfers.active > 0 || transfers.failed > 0) && (
        <div role="status" className="mb-2 flex flex-wrap items-center gap-4 rounded-md bg-inset px-3 py-2 text-sm">
          {transfers.active > 0 && <span>{l.transferring} <bdi className="font-semibold">{transfers.active}</bdi></span>}
          {transfers.failed > 0 && <span className="text-danger">{l.issues} <bdi className="font-semibold">{transfers.failed}</bdi></span>}
        </div>
      )}
      {failed && (
        <div className="mb-2 flex flex-wrap items-center gap-3 rounded-md border border-subtle bg-surface p-3 text-sm">
          <p className="grow text-secondary" role="status">{l.failure}</p>
          <button type="button" className="btn-secondary" onClick={retry}>{t("library.loadFailedRetry")}</button>
        </div>
      )}
      {loading && <p role="status" className="py-3 text-sm text-secondary">{l.loading}</p>}
      {!rows.length && !failed && !loading && (
        <div className="flex flex-wrap items-center gap-3 rounded-md border border-subtle bg-surface px-4 py-5 text-sm text-secondary">
          <IconClock size={20} />
          <p className="grow">{mode === "active" ? l.inactive : l.empty}</p>
          <button type="button" className="btn-secondary" onClick={onQuickConnect}>
            {t("library.paletteConnectAddress")}
          </button>
        </div>
      )}
      {rows.length > 0 && (
        <div className="rounded-md border border-subtle bg-surface">
          <table className="w-full table-fixed border-collapse text-start text-sm" aria-label={l[mode]}>
            <thead className="border-b border-subtle text-xs text-secondary">
              <tr className="text-start [&>th]:px-3 [&>th]:py-2.5 [&>th]:text-start [&>th]:font-medium">
                <th scope="col">{l.device}</th>
                <th scope="col" className="hidden w-32 @[56rem]:table-cell">{l.protocol}</th>
                <th scope="col" className="hidden w-36 @[33rem]:table-cell">{l.status}</th>
                <th scope="col" className="hidden w-44 @[45rem]:table-cell">{l.time}</th>
                <th scope="col" className="hidden w-24 @[62rem]:table-cell">{l.duration}</th>
                <th scope="col" className="w-36"><span className="sr-only">{l.action}</span></th>
              </tr>
            </thead>
            <tbody>
              {rows.map(row => {
                const { host } = row;
                const status = (
                  <span className={"inline-flex items-center gap-1.5 text-xs " + colors[row.tone]}>
                    <span className="size-1.5 shrink-0 rounded-full bg-current" />
                    {row.status}
                  </span>
                );
                return (
                  <tr key={row.key} className="border-b border-subtle last:border-none hover:bg-inset/50 [&>td]:px-3 [&>td]:py-2.5">
                    <th scope="row" className="px-3 py-2.5 text-start font-medium">
                      <span className="block truncate" title={row.name}><bdi>{row.name}</bdi></span>
                      <span className="block truncate text-xs font-normal text-secondary">
                        {row.group && <bdi>{row.group}</bdi>}
                        <span className="@[56rem]:hidden">{row.group && " · "}<bdi>{row.protocol}</bdi></span>
                      </span>
                      <span className="@[33rem]:hidden">{status}</span>
                    </th>
                    <td className="hidden text-xs text-secondary @[56rem]:table-cell"><bdi>{row.protocol}</bdi></td>
                    <td className="hidden @[33rem]:table-cell">{status}</td>
                    <td className="hidden text-xs text-secondary @[45rem]:table-cell">{row.time}</td>
                    <td className="hidden text-xs tabular-nums text-secondary @[62rem]:table-cell">
                      <ActivityDuration startedAt={row.live ? row.startedAt : null} duration={row.duration} title={l.duration} />
                    </td>
                    <td>
                      <div className="flex items-center justify-end gap-1">
                        {row.focus ? (
                          <button type="button" className="min-h-8 px-1 text-xs font-semibold text-accent hover:underline"
                            aria-label={l.focus + " · " + row.name} onClick={row.focus}>{l.focus}</button>
                        ) : !row.live && host ? (
                          <button type="button" className="min-h-8 px-1 text-xs font-semibold text-accent hover:underline"
                            aria-label={t("overlay.reconnect") + " · " + row.name} onClick={() => onConnect(host)}>
                            {t("overlay.reconnect")}
                          </button>
                        ) : null}
                        <button type="button" title={l.details} aria-label={l.details + " · " + row.name}
                          aria-haspopup="dialog" className="grid size-8 shrink-0 place-items-center rounded-sm text-secondary hover:bg-inset"
                          onClick={() => setDetailKey(row.key)}><IconInfo size={16} /></button>
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
      {detail && (
        <Dialog title={l.details} onClose={() => setDetailKey(null)} width={440}>
          <h3 className="mb-3 break-words text-lg font-semibold"><bdi>{detail.name}</bdi></h3>
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-3 text-sm">
            {[
              [t("host.group"), detail.group], [l.status, detail.status], [l.protocol, detail.protocol],
              [l.route, detail.route], [l.time, detail.time], [l.duration, detail.duration], [l.source, detail.source],
            ].map(([label, value]) => value && (
              <div className="contents" key={label}>
                <dt className="text-secondary">{label}</dt>
                <dd className="break-words text-end font-medium">
                  {label === l.duration
                    ? <ActivityDuration startedAt={detail.live ? detail.startedAt : null} duration={detail.duration} title={l.duration} />
                    : <bdi>{value}</bdi>}
                </dd>
              </div>
            ))}
          </dl>
        </Dialog>
      )}
    </section>
  );
}
