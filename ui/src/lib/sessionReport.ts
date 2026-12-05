import type { ConnectionQuality } from "./connectionQuality";
import type { ProtocolKind, SessionState, SessionStats } from "./types";

const failureCodes = new Set([
  "auth-failed", "boundary-approval-timeout", "boundary-declined", "boundary-input-stalled",
  "boundary-receiver-off", "boundary-unreachable", "certificate-changed", "certificate-untrusted",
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
  firstFrameMs?: number | null;
  recoveryFrameMs?: number | null;
}

export function sessionReport({
  protocol, state, quality, stats, size, localOffline, firstFrameMs, recoveryFrameMs,
}: ReportInput): string {
  const lines = [
    "OraxDesk connection diagnostics",
    `Protocol: ${protocol}`,
    `State: ${state.state}`,
    `Local network offline: ${localOffline ? "yes" : "not reported"}`,
  ];
  for (const [label, value] of [
    ["Connect to first framebuffer", firstFrameMs],
    ["Interruption to recovered framebuffer", recoveryFrameMs],
  ] as const) {
    if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
      lines.push(`${label}: ${Math.round(value)} ms`);
    }
  }
  const sample = quality?.sample;
  if (state.state !== "connected" && (sample || stats || size)) {
    lines.push("Measurements: last connected sample");
  }
  const delay = sample?.rttMs ?? stats?.rtt_ms;
  const rate = sample?.receivedFps ?? stats?.fps;
  if (sample) {
    if (sample.route === "direct" || sample.route === "relay" || sample.route === "unknown") {
      lines.push(`Route: ${sample.route}`);
    }
    if (sample.screenSlow !== undefined) lines.push(`Slow screen transfer: ${sample.screenSlow ? "yes" : "no"}`);
  }
  if (typeof delay === "number" && Number.isFinite(delay) && delay > 0) {
    const label = stats?.rtt_source === "update-pipeline" ? "Screen update time" : "RTT";
    lines.push(`${label}: ${Math.round(delay)} ms`);
  }
  if (typeof rate === "number" && Number.isFinite(rate) && rate >= 0) {
    lines.push(`Received frames: ${rate.toFixed(1)} fps`);
  }
  for (const [label, value] of [
    ["Receive rate", stats?.throughput_bps],
    ["Send rate", stats?.throughput_up_bps],
  ] as const) {
    if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
      lines.push(`${label}: ${Math.round(value / 1000)} kbps`);
    }
  }
  if (size && Number.isSafeInteger(size.w) && Number.isSafeInteger(size.h) && size.w > 0 && size.h > 0) {
    lines.push(`Received picture: ${size.w}x${size.h}`);
  }
  if ((state.state === "reconnecting" || state.state === "disconnected") &&
      state.symbol && failureCodes.has(state.symbol)) {
    lines.push(`Failure code: ${state.symbol}`);
  }
  return lines.join("\n");
}
