import { describe, expect, it } from "vitest";
import { updateConnectionQuality } from "./connectionQuality";
import { supportHealth, elapsedLabel, hasDisplayStats } from "./supportHealth";
import type { SessionStats } from "./types";

const live = { state: "connected" } as const;
const stats = (rtt_ms: number, rtt_source: SessionStats["rtt_source"] = "fence") =>
  ({ rtt_ms, rtt_source } as SessionStats);

describe("support session health", () => {
  it("never grades an empty, invalid or pipeline-only measurement", () => {
    for (const sample of [null, stats(0), stats(-1), stats(Infinity), stats(1, "none"), stats(1, "update-pipeline")]) {
      expect(supportHealth(live, false, sample, null)).toBe("unavailable");
    }
  });
  it("gives connection state, local offline and slow delivery priority", () => {
    const slow = updateConnectionQuality(null, { route: "relay", rttMs: 12, screenSlow: true });
    expect(supportHealth(live, false, null, slow)).toBe("limited");
    expect(supportHealth(live, true, stats(22), null)).toBe("offline");
    expect(supportHealth({ state: "reconnecting", reason: "", attempt: 1, next_retry_ms: 0 },
      false, stats(22), null)).toBe("reconnecting");
    expect(supportHealth({ state: "disconnected", reason: "", can_retry: true },
      false, stats(22), null)).toBe("disconnected");
  });
  it("uses conservative RTT bands and ignores missing Boundary latency", () => {
    expect([49, 50, 149, 150, 449, 450].map(rtt => supportHealth(live, false, stats(rtt), null)))
      .toEqual(["excellent", "good", "good", "limited", "limited", "poor"]);
    expect(supportHealth(live, false, null,
      updateConnectionQuality(null, { route: "unknown", rttMs: null }))).toBe("unavailable");
  });
  it("rejects missing or malformed stats while allowing an idle display", () => {
    const idle = { ...stats(12), throughput_bps: 0, fps: 0, decode_ms: 0, bytes_received: 0, current_encoding: 7 };
    expect(hasDisplayStats(idle)).toBe(true);
    expect(hasDisplayStats({ ...idle, fps: NaN })).toBe(false);
    expect(hasDisplayStats(stats(12))).toBe(false);
    expect(hasDisplayStats(null)).toBe(false);
  });
  it("does not wrap elapsed hours", () => {
    expect(elapsedLabel(90123000)).toBe("25:02:03");
    expect(elapsedLabel(-1)).toBe("00:00:00");
  });
});
