import { version } from "../../package.json";
import type { ConnectionQuality } from "./connectionQuality";
import { isProtocolKind, type ProtocolKind, type SessionState, type SessionStats } from "./types";

const failureCodes = new Set([
  "auth-failed", "boundary-approval-timeout", "boundary-declined", "boundary-input-stalled",
  "boundary-receiver-off", "boundary-route-timeout", "boundary-unreachable", "certificate-changed", "certificate-untrusted",
  "connect-refused", "dns-failed", "invitation-spent", "legacy-tls-required",
  "legacy-tls-unavailable", "nla-refused", "ntlm-refused-by-policy", "peer-reset",
  "security-refused", "ssh-auth-failed", "ssh-connect-failed", "ssh-host-key-changed",
  "ssh-host-key-rejected", "ssh-host-key-unknown", "ssh-timeout", "ssh-unresponsive", "timed-out",
]);

interface ReportInput {
  protocol: ProtocolKind;
  state: SessionState;
  quality: ConnectionQuality | null;
  stats: SessionStats | null;
  size: { w: number; h: number } | null;
  localOffline: boolean;
  sessionId?: string | null;
  osVersion?: string;
  stages?: ReturnType<typeof import("./supportTiming").firstPictureStages>;
}

export function sessionReport({ protocol, state, quality, stats, size, localOffline, sessionId, osVersion, stages }: ReportInput): string {
  const lines = [
    "OraxDesk connection diagnostics",
    `Application: OraxDesk ${version}`,
    `Protocol: ${isProtocolKind(protocol) ? protocol : "unknown"}`,
    `State: ${state.state}`,
    `Local network offline: ${localOffline ? "yes" : "not reported"}`,
  ];
  // Only a short reference to a UUIDv4 produced by the app. Never include
  // user labels, opaque identifiers or arbitrary strings from the shell.
  if (typeof sessionId === "string" && /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/i.test(sessionId)) {
    lines.push(`Session reference: ${sessionId.slice(0, 8)}`);
  }
  if (typeof osVersion === "string" && /^\d{1,2}(?:\.\d{1,6}){1,2}$/.test(osVersion)) {
    lines.push(`Local OS version: ${osVersion}`);
  }
  const sample = quality?.sample;
  if (state.state !== "connected" && (sample || stats || size)) {
    lines.push("Measurements: last connected sample");
  }
  const delay = sample?.rttMs ?? (stats?.rtt_source === "none" ? null : stats?.rtt_ms);
  const rate = sample?.receivedFps ?? stats?.fps;
  if (sample) {
    if (sample.route === "direct" || sample.route === "relay" || sample.route === "unknown") {
      lines.push(`Route: ${sample.route}`);
    }
    if (sample.screenSlow !== undefined) lines.push(`Slow screen transfer: ${sample.screenSlow ? "yes" : "no"}`);
  }
  if (typeof delay === "number" && Number.isFinite(delay) && delay > 0) {
    const label = !sample?.rttMs && stats?.rtt_source === "update-pipeline" ? "Screen update time" : "RTT";
    lines.push(`${label}: ${Math.round(delay)} ms`);
  }
  if (typeof rate === "number" && Number.isFinite(rate) && rate >= 0) {
    lines.push(`Received frames: ${rate.toFixed(1)} fps`);
  }
  if (size && Number.isSafeInteger(size.w) && Number.isSafeInteger(size.h) && size.w > 0 && size.h > 0) {
    lines.push(`Received picture: ${size.w}x${size.h}`);
  }
  if ((state.state === "reconnecting" || state.state === "disconnected") &&
      state.symbol && failureCodes.has(state.symbol)) {
    lines.push(`Failure code: ${state.symbol}`);
  }
  if (protocol === "boundary" && stages) {
    const { lookup, setup, picture, total } = stages;
    if ([lookup, setup, picture, total].every(n => Number.isSafeInteger(n) && n >= 0) &&
        lookup + setup + picture === total) {
      lines.push(`Number lookup: ${lookup} ms`, `Lookup complete to confirmation: ${setup} ms`,
        `Confirmation to first draw: ${picture} ms`, `Connect to first draw: ${total} ms`);
    }
  }
  return lines.join("\n");
}
