import { isIpv6Literal, parseConnectTarget, type TargetResult } from "./address";
import { normalizeDeviceNumber } from "./help";
import type { ProtocolKind } from "./types";

/** Use the same identity check for a typed profile and a discovery result. */
export function canonicalAddress(address: string): string {
  const value = address.trim().toLowerCase().replace(/\.+$/, "");
  if (!value.includes(":")) return value;
  const [ip, zone] = value.replace(/^\[|\]$/g, "").split("%");
  try {
    return new URL("http://[" + ip + "]/").hostname + (zone ? "%" + zone : "");
  } catch {
    return value;
  }
}

export const entryCopy = {
  en: {
    endpoint: "Device and protocol", access: "Access and settings", next: "Continue", back: "Back",
    credentials: "Remove the password from the address. Use the sign-in prompt instead.",
    protocol: "Select the protocol named in the address or remove its prefix.",
    sftp: "For SFTP, open Files in a VNC or RDP session when the remote SSH service is available.",
    invalidName: "Use a display name without control characters, or leave it blank.",
    address: "Enter a host name or IP address. You can include the port.",
    key: "Choose a private key file or select another sign-in method.",
    auto: "Auto",
  },
  ar: {
    endpoint: "الجهاز والبروتوكول", access: "الوصول والإعدادات", next: "متابعة", back: "رجوع",
    credentials: "احذف كلمة المرور من العنوان وأدخلها عند طلب تسجيل الدخول.",
    protocol: "اختر البروتوكول المكتوب في العنوان أو احذف بادئته.",
    sftp: "لنقل الملفات عبر SFTP، افتح «الملفات» في جلسة VNC أو RDP عند توفّر خدمة SSH على الجهاز البعيد.",
    invalidName: "استخدم اسمًا خاليًا من محارف التحكم أو اتركه فارغًا.",
    address: "أدخل اسم المضيف أو عنوان IP. يمكنك تضمين رقم المنفذ.",
    key: "اختر ملف المفتاح الخاص أو طريقة أخرى لتسجيل الدخول.",
    auto: "تلقائي",
  },
};

/** Userinfo is never an authentication channel. Also guard old recent entries. */
export function embeddedPassword(value: string): boolean {
  const authority = value.trim().replace(/^[a-z]+:\/\//i, "");
  const at = authority.lastIndexOf("@");
  return at >= 0 && /:|%3a/i.test(authority.slice(0, at));
}

/** Keep the shared parser's VNC displays and IPv6 syntax. Reject malformed IPs
 * and extra port delimiters before a target reaches an IPC command. */
export function parseDeviceEntry(raw: string, protocol?: ProtocolKind): TargetResult {
  if (embeddedPassword(raw) || /[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]/.test(raw)) {
    return { ok: false, error: "address.badChars" };
  }
  const parsed = parseConnectTarget(raw, protocol);
  if (!parsed.ok) return parsed;
  const { address } = parsed.target;
  if ((address.includes(":") && !isIpv6Literal(address)) ||
      (/^\d+\.\d+\.\d+\.\d+$/.test(address) && address.split(".").some(v => v.length > 3 || Number(v) > 255))) {
    return { ok: false, error: "address.badChars" };
  }
  return parsed;
}

export function parseQuickEntry(raw: string, choice: ProtocolKind | null): TargetResult {
  const number = /^\d+\.\d+\.\d+\.\d+$/.test(raw.trim()) ? null : normalizeDeviceNumber(raw);
  if (number) {
    return { ok: true, target: { address: number, port: 0, protocol: "boundary", explicitPort: false, username: null } };
  }
  return parseDeviceEntry(raw, /^[a-f0-9]{64}$/i.test(raw.trim()) ? "boundary" : choice ?? undefined);
}
