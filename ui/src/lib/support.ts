/**
 * Get help: this computer shared over Boundary, from inside OraxDesk.
 *
 * Rust owns everything (`src-tauri/src/commands/support.rs`). It sends the
 * whole picture as one `SupportView` on `support://state` whenever anything
 * changes, and every action is a command. The window keeps nothing of its own
 * apart from the code service URL, which is remembered here and handed to
 * Rust when the main window starts.
 */
import { useEffect, useState } from "react";
import type { MessageKey } from "./i18n";
import { mustInvoke, safeInvoke, safeListen } from "./tauri";

/**
 * Tell the app which registry this computer talks to.
 *
 * The app stores it, and every registry command checks the origin it is given
 * against that stored one. It is why a compromised webview cannot point the
 * signed calls at a host of its own.
 */
export function setRegistryOrigin(url: string): Promise<null> {
  return mustInvoke<null>("registry_set_origin", { url });
}

export type NetworkProfile =
  | { mode: "Automatic" }
  | { mode: "Private"; address: string }
  | { mode: "Relay"; url: string };

export interface BoundaryGrants {
  tools: boolean;
  files: boolean;
  clipboard: boolean;
  audio: boolean;
}

export const noBoundaryGrants: BoundaryGrants = {
  tools: false, files: false, clipboard: false, audio: false,
};

export interface PairedHelper {
  id: string;
  name: string;
  control: boolean;
  tools: boolean;
  commands?: boolean | null;
  files?: boolean | null;
  clipboard?: boolean;
  audio?: boolean;
  added: number;
}

export interface SupportView {
  receivedFiles?: number;
  displays: { id: number; name: string }[];
  display: number | null;
  screenPermission: boolean;
  inputPermission: boolean;
  status: string;
  error: boolean;
  sharing: boolean;
  connected: boolean;
  invitation: string | null;
  code: string | null;
  codeBusy: boolean;
  codesAvailable: boolean;
  codeMessage: string;
  codeService: string;
  pending: { name: string; peer: string; tools: boolean; separateGrants: boolean } | null;
  helper: { name: string; peer: string; paired: boolean } | null;
  control: boolean;
  toolsOffered: boolean;
  grants: BoundaryGrants;
  audioAvailable: boolean;
  separateGrants: boolean;
  tools: boolean;
  activity: string[];
  clipboardTooLong?: boolean;
  route: string | null;
  warning: string | null;
  network: NetworkProfile;
  networkLabel: string;
  networkError: string | null;
  unattended: {
    enabled: boolean;
    receiveRequests?: boolean;
    reachable: boolean;
    machineId: string;
    autostart: boolean;
    autostartAvailable?: boolean;
    helpers: PairedHelper[];
    hasPassword: boolean;
    passwordFullAccess?: boolean;
    minPassword: number;
    message: string;
    error: boolean;
    failureReason?: "receiver-busy" | "no-display";
    /** Every helper connected unattended right now. */
    active: { id: number; name: string; control: boolean; tools: boolean; grants: BoundaryGrants; activity: string[]; clipboardTooLong?: boolean }[];
    /** A helper that is not paired asking to come in by this computer's ID. */
    ask: { name: string; peer: string; tools: boolean; separateGrants: boolean } | null;
  };
}

export function unattendedIssue(
  state: SupportView["unattended"] | undefined,
): { label: MessageKey; detail: MessageKey; recoverable: boolean } | null {
  if (!state?.error) return null;
  switch (state.failureReason) {
    case "receiver-busy":
      return { label: "device.receivingElsewhere", detail: "device.receivingElsewhereHint", recoverable: true };
    case "no-display":
      return { label: "device.receivingUnavailable", detail: "device.receivingNoDisplay", recoverable: false };
    default:
      return { label: "device.receivingUnavailable", detail: "device.receivingErrorHint", recoverable: false };
  }
}

export const SUPPORT_EVENT = "support://state";
const CODE_SERVICE_KEY = "deskvnc.support.codeService";

/** The latest view, or null until Rust has answered. */
export function useSupport(): SupportView | null {
  const [view, setView] = useState<SupportView | null>(null);
  useEffect(() => {
    let alive = true;
    let unlisten: (() => void) | undefined;
    void safeListen<SupportView>(SUPPORT_EVENT, (next) => {
      if (alive) setView(next);
    }).then((fn) => {
      if (alive) unlisten = fn;
      else fn();
    });
    void safeInvoke<SupportView | null>("support_state", undefined, null).then((first) => {
      if (alive && first) setView((current) => current ?? first);
    });
    return () => {
      alive = false;
      unlisten?.();
    };
  }, []);
  return view;
}

export function rememberedCodeService(): string {
  try {
    return localStorage.getItem(CODE_SERVICE_KEY) ?? "";
  } catch {
    return "";
  }
}

export async function setCodeService(url: string): Promise<void> {
  await mustInvoke("support_set_code_service", { url });
  try {
    localStorage.setItem(CODE_SERVICE_KEY, url.trim());
  } catch {
    // Blocked storage: the setting lasts until OraxDesk quits.
  }
}

/** An ID shortened for display; Copy gives the whole one. */
export function shortId(id: string): string {
  return id.length > 16 ? `${id.slice(0, 8)}…${id.slice(-8)}` : id;
}

export const support = {
  share: () => mustInvoke("support_share"),
  stop: () => mustInvoke("support_stop"),
  fullInvitation: () => mustInvoke("support_full_invitation"),
  refreshDisplays: () => mustInvoke("support_refresh_displays"),
  setDisplay: (id: number) => mustInvoke("support_set_display", { id }),
  answer: (decision: "control" | "view" | "deny", allowTools: boolean, grants?: BoundaryGrants) =>
    mustInvoke("support_answer", { decision, allowTools, grants }),
  answerAsk: (decision: "control" | "view" | "deny", allowTools: boolean, pair: boolean, grants?: BoundaryGrants) =>
    mustInvoke("support_answer_ask", { decision, allowTools, pair, grants }),
  setControl: (allowed: boolean) => mustInvoke("support_set_control", { allowed }),
  setTools: (allowed: boolean, grants?: BoundaryGrants) => mustInvoke("support_set_tools", { allowed, grants }),
  pair: () => mustInvoke("support_pair"),
  setReceiveRequests: (enabled: boolean) => mustInvoke("support_set_receive_requests", { enabled }),
  setUnattended: (enabled: boolean) => mustInvoke("support_set_unattended", { enabled }),
  setHelper: (id: string, control: boolean, grants: BoundaryGrants) =>
    mustInvoke("support_set_helper", { id, control, tools: grants.tools, grants }),
  removeHelper: (id: string) => mustInvoke("support_remove_helper", { id }),
  setPassword: (password: string | null, fullAccess = false) =>
    mustInvoke("support_set_password", { password, fullAccess }),
  setAutostart: (enabled: boolean) => mustInvoke("support_set_autostart", { enabled }),
  endUnattended: (id: number) => mustInvoke("support_end_unattended", { id }),
  stopUnattendedTools: (id: number, permission?: keyof BoundaryGrants) => mustInvoke("support_stop_unattended_tools", { id, permission }),
  requestScreenPermission: () => mustInvoke("support_request_screen_permission"),
  openInputSettings: () => mustInvoke("support_open_input_settings"),
  openTimeSettings: () => mustInvoke("support_open_time_settings"),
  saveNetwork: (profile: NetworkProfile) => mustInvoke("support_save_network", { profile }),
};

/**
 * The optional Orax registry (Cloudflare Worker + D1). It is a second way to
 * turn an invitation into a short code; the shared code service and the full
 * invitation keep working exactly as before when no registry is set.
 */
const REGISTRY_URL_KEY = "deskvnc.support.registryUrl";

export function rememberedRegistryUrl(): string {
  try {
    return localStorage.getItem(REGISTRY_URL_KEY) ?? "";
  } catch {
    return "";
  }
}

/**
 * Remember the registry URL, in the webview and in the app.
 *
 * The APP's copy is the one that matters: every registry call is signed with
 * this computer's registry key, so the origin it is sent to decides who sees
 * a signature made with a secret. The webview's copy is a convenience for
 * the field; the commands check against the app's, so a compromised webview
 * cannot point the signed calls somewhere else.
 *
 * Store the native setting before updating the webview cache so rejected
 * overrides never appear to have been applied.
 */
export async function rememberRegistryUrl(url: string): Promise<void> {
  const target = url.trim();
  await setRegistryOrigin(target);
  try {
    localStorage.setItem(REGISTRY_URL_KEY, target);
  } catch {
    // The app already saved the setting.
  }
}

export interface RegistryHealth {
  status: string;
  api: string;
  db: string;
  invitation_key: string;
}

export interface RegistryCode {
  code: string;
  expires_at: number;
  /** Only on the first response; Rust never keeps it in the clear. */
  revoke_token: string | null;
}

/** The public record of a device in the registry. */
export interface RegistryDevice {
  id: string;
  fingerprint: string;
  number: string | null;
  protocol_version: number;
  client_version: string | null;
  created_at: number;
  revoked_at: number | null;
}

export const registry = {
  health: (url: string) => mustInvoke<RegistryHealth>("registry_health", { url }),
  origin: () => mustInvoke<string>("registry_origin"),
  autoRegister: () => mustInvoke<boolean>("registry_auto_register"),
  setAutoRegister: (enabled: boolean) =>
    mustInvoke<void>("registry_set_auto_register", { enabled }),
  /**
   * Register this computer under its machine key.
   *
   * Idempotent, and the prerequisite for everything else: a device number is
   * only in the registry once the device has registered, so a lookup of a
   * number that was read off a screen answers "no such device" until this
   * has run at least once.
   */
  registerDevice: (url: string) =>
    mustInvoke<RegistryDevice>("registry_register_device", { url }),
  createCode: (url: string, invitation: string, ttlSeconds?: number) =>
    mustInvoke<RegistryCode>("registry_create_code", { url, invitation, ttlSeconds }),
  resolveCode: (url: string, code: string) =>
    mustInvoke<string>("registry_resolve_code", { url, code }),
  /** The device a nine-digit number belongs to. */
  lookupNumber: (url: string, number: string) =>
    mustInvoke<RegistryDevice>("registry_lookup_number", { url, number }),
  revokeCode: (url: string, revokeToken: string) =>
    mustInvoke<void>("registry_revoke_code", { url, revokeToken }),
};
