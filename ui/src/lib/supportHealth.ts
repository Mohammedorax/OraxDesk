import type { ConnectionQuality } from "./connectionQuality";
import type { SessionState, SessionStats } from "./types";

// RTT describes responsiveness only. Throughput and FPS can legitimately
// fall to zero while a healthy desktop is idle.
export function supportHealth(
  state: SessionState,
  localOffline: boolean,
  stats: SessionStats | null,
  quality: ConnectionQuality | null,
) {
  if (state.state !== "connected") return state.state;
  if (localOffline) return "offline";
  const latency = quality?.sample.rttMs ??
    (stats?.rtt_source === "fence" || stats?.rtt_source === "idle-probe" ? stats.rtt_ms : null);
  if (latency !== null && Number.isFinite(latency) && latency >= 450) return "poor";
  if (quality?.weak || quality?.sample.screenSlow) return "limited";
  if (latency === null || !Number.isFinite(latency) || latency <= 0) return "unavailable";
  if (latency < 50) return "excellent";
  return latency < 150 ? "good" : "limited";
}

export function elapsedLabel(ms: number): string {
  const seconds = Math.floor(Math.max(0, ms) / 1000);
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map(value => String(value).padStart(2, "0")).join(":");
}

// Never render a partially decoded stats payload as zero traffic, and never
// call toFixed on a missing rate in the details dialog.
export function hasDisplayStats(stats: SessionStats | null | undefined): stats is SessionStats {
  return !!stats && [stats.throughput_bps, stats.fps, stats.decode_ms, stats.bytes_received]
    .every(value => Number.isFinite(value) && value >= 0) && Number.isInteger(stats.current_encoding);
}
