import type { BoundaryNetwork } from "./types";

export interface ConnectionQuality {
  sample: BoundaryNetwork;
  weak: boolean;
  cause: "screen" | "latency" | "both" | null;
  consecutive: number;
}

// Boundary reports once per second. Require three readings to enter or leave
// the warning, with a lower recovery threshold to avoid flickering.
const HIGH_LATENCY_MS = 450;
const RECOVERY_LATENCY_MS = 300;
const REQUIRED_READINGS = 3;

export function updateConnectionQuality(
  previous: ConnectionQuality | null,
  { route, rttMs, screenSlow, receivedFps }: BoundaryNetwork,
): ConnectionQuality {
  const latency = rttMs !== null && Number.isFinite(rttMs) && rttMs > 0 ? rttMs : null;
  const sameRoute = previous?.sample.route === route;
  const weak = sameRoute && previous.weak;
  const cause = sameRoute ? previous.cause : null;
  const highLatency = latency !== null && latency >= HIGH_LATENCY_MS;
  const observedCause = screenSlow === true ? (highLatency ? "both" : "screen")
    : highLatency ? "latency" : null;
  const recovered = screenSlow !== true && (latency !== null
    ? latency <= RECOVERY_LATENCY_MS
    : screenSlow === false && cause === "screen");
  const qualifies = weak ? recovered : observedCause !== null;
  const sample = { route, rttMs: latency, screenSlow, receivedFps };
  const streak = sameRoute ? previous.consecutive : 0;
  const consecutive = qualifies ? streak + 1 : 0;
  if (consecutive >= REQUIRED_READINGS) {
    return { sample, weak: !weak, cause: weak ? null : observedCause, consecutive: 0 };
  }
  return { sample, weak, cause: weak ? observedCause ?? cause : null, consecutive };
}
