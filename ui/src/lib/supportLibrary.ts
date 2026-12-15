import { useMemo, useState } from "react";
import type { HostProfile } from "./types";
import { useLang } from "./i18n";

const en = {
  offline: "This computer appears offline. Check your network connection. Local devices may still be reachable.",
  dashboard: "Dashboard", devices: "Devices", active: "Active sessions", history: "Session history",
  expand: "Expand sidebar", collapse: "Collapse sidebar", add: "Add device", quick: "Quick access",
  pinned: "Pinned", pin: "Pin to top", unpin: "Unpin", previous: "Move earlier", next: "Move later",
  more: "More actions", details: "Device details", id: "Profile ID", number: "Device number",
  copy: "Copy profile ID", saved: "Saved devices", showAll: "View all", sort: "Sort by",
  status: "Status", anyStatus: "All statuses", anyProtocol: "All protocols", open: "Active session",
  connected: "Connected", reset: "Clear filters", noMatches: "No devices match these filters",
  favoritesFirst: "Favorites first", order: "Favorite order", last: "Last opened",
  favoriteHint: "Star a saved device to keep it here.",
  config: "Connection settings", terminal: "SSH terminal", desktop: "Remote desktop", screen: "Screen sharing",
  transfer: "For SFTP, open Files during a VNC or RDP session. SSH access is required.",
  confirmation: "Forget the saved server key?", confirmBody: "Only continue if you can verify the new key on the next connection.",
};
const ar: Record<keyof typeof en, string> = {
  offline: "يبدو أن هذا الحاسوب غير متصل بالإنترنت. تحقّق من اتصال الشبكة. قد تظل الأجهزة المحلية متاحة.",
  dashboard: "لوحة التحكم", devices: "الأجهزة", active: "الجلسات النشطة", history: "سجل الجلسات",
  expand: "توسيع الشريط الجانبي", collapse: "طي الشريط الجانبي", add: "إضافة جهاز", quick: "وصول سريع",
  pinned: "مثبّت", pin: "تثبيت في المقدمة", unpin: "إلغاء التثبيت", previous: "تقديم", next: "تأخير",
  more: "المزيد من الإجراءات", details: "تفاصيل الجهاز", id: "معرّف الملف الشخصي", number: "رقم الجهاز",
  copy: "نسخ معرّف الملف", saved: "الأجهزة المحفوظة", showAll: "عرض الكل", sort: "ترتيب حسب",
  status: "الحالة", anyStatus: "جميع الحالات", anyProtocol: "جميع البروتوكولات", open: "جلسة نشطة",
  connected: "متصل", reset: "مسح عوامل التصفية", noMatches: "لا توجد أجهزة تطابق عوامل التصفية",
  favoritesFirst: "المفضلة أولًا", order: "ترتيب المفضلة", last: "آخر فتح",
  favoriteHint: "أضف جهازًا محفوظًا إلى المفضلة ليظهر هنا.",
  config: "إعدادات الاتصال", terminal: "طرفية SSH", desktop: "سطح المكتب البعيد", screen: "مشاركة الشاشة",
  transfer: "لنقل الملفات عبر SFTP، افتح لوحة الملفات أثناء جلسة VNC أو RDP. يتطلب ذلك صلاحية SSH.",
  confirmation: "هل تريد نسيان مفتاح الخادم المحفوظ؟", confirmBody: "تابع فقط إذا كان بإمكانك التحقق من المفتاح الجديد عند الاتصال القادم.",
};
export function useLibraryLabels() {
  return useLang() === "ar" ? ar : en;
}

export type DeviceStatus = "connected" | "open";
export type DeviceFilters = {
  status: "all" | DeviceStatus | "unknown";
  protocol: string;
  sort: "name" | "last" | "favorites" | "status" | "order";
};
export const defaultFilters: DeviceFilters = { status: "all", protocol: "all", sort: "name" };

interface Order { pinned: string[]; other: string[] }
const storageKey = "deskvnc.library.favoriteOrder.v1";
function readOrder(): Order {
  try {
    const value = JSON.parse(localStorage.getItem(storageKey) ?? "null");
    if ([value?.pinned, value?.other].every(ids => Array.isArray(ids) && ids.every(id => typeof id === "string"))) {
      return { pinned: value.pinned, other: value.other };
    }
  } catch { /* Storage can be disabled. Keep changes in memory. */ }
  return { pinned: [], other: [] };
}

// Favorites stay owned by HostsContext. Only ordering and pinned IDs are local preferences.
export function useFavoriteOrder(hosts: HostProfile[]) {
  const [order, setOrder] = useState(readOrder);
  return useMemo(() => {
    const remaining = new Map(hosts.filter(h => h.favorite).map(h => [h.id, h]));
    function take(ids: string[]) {
      return ids.flatMap(id => {
        const host = remaining.get(id);
        remaining.delete(id);
        return host ? [host] : [];
      });
    }
    const pinned = take(order.pinned);
    const other = [...take(order.other), ...remaining.values()];
    const favorites = [...pinned, ...other];
    const index = new Map(favorites.map((host, i) => [host.id, i]));
    function save(next: Order) {
      setOrder(next);
      try { localStorage.setItem(storageKey, JSON.stringify(next)); } catch { /* Session only. */ }
    }
    function actions(id: string) {
      const position = index.get(id);
      if (position === undefined) return null;
      const isPinned = position < pinned.length;
      const rows = { pinned: pinned.map(h => h.id), other: other.map(h => h.id) };
      const from = isPinned ? rows.pinned : rows.other;
      const to = isPinned ? rows.other : rows.pinned;
      const i = from.indexOf(id);
      return {
        isPinned,
        toggle: () => {
          from.splice(i, 1);
          to.unshift(id);
          save(rows);
        },
        move: (step: -1 | 1) => {
          if (!from[i + step]) return;
          from.splice(i, 1);
          from.splice(i + step, 0, id);
          save(rows);
        },
        first: i === 0,
        last: i === from.length - 1,
      };
    }
    return { favorites, index, pinnedCount: pinned.length, actions };
  }, [hosts, order]);
}
