import { describe, expect, it } from "vitest";
import { updateConnectionQuality, type ConnectionQuality } from "./connectionQuality";
import type { BoundaryNetwork } from "./types";

function readings(values: Array<number | null>, route: BoundaryNetwork["route"] = "direct", initial: ConnectionQuality | null = null) {
  return values.reduce<ConnectionQuality | null>(
    (quality, rttMs) => updateConnectionQuality(quality, { route, rttMs }),
    initial,
  );
}

describe("Boundary connection quality", () => {
  it("detects slow screen transfer with low RTT and recovers when delivery clears", () => {
    const slow = { route: "direct", rttMs: 35, screenSlow: true } as const;
    const progress = [slow, slow].reduce<ConnectionQuality | null>(updateConnectionQuality, null);
    expect(progress?.weak).toBe(false);
    const weak = updateConnectionQuality(progress, slow);
    expect(weak).toMatchObject({ weak: true, cause: "screen" });
    const clear = { ...slow, screenSlow: false };
    expect([clear, clear, clear].reduce(updateConnectionQuality, weak)).toMatchObject({ weak: false, cause: null });
  });
  it("requires sustained latency at or above the warning threshold", () => {
    expect(readings([450, 520])?.weak).toBe(false);
    expect(readings([450, 520, 449, 520, 520])?.weak).toBe(false);
    expect(readings([450, 520, 450])?.weak).toBe(true);
  });

  it("requires sustained recovery before it can warn again", () => {
    const weak = readings([500, 500, 500]);
    expect(readings([300, 301, 300, 300], "direct", weak)?.weak).toBe(true);
    const recovered = readings([300, 290, 300], "direct", weak);
    expect(recovered?.weak).toBe(false);
    expect(readings([500, 500], "direct", recovered)?.weak).toBe(false);
    expect(readings([500, 500, 500], "direct", recovered)?.weak).toBe(true);
  });

  it("starts a new streak when the path changes or measurement is unavailable", () => {
    const direct = readings([500, 500]);
    expect(readings([500], "relay", direct)?.weak).toBe(false);
    expect(readings([500, 500, null, 500, 500])?.weak).toBe(false);
    expect(readings([0, -1, Infinity])?.sample.rttMs).toBeNull();
    expect(readings([500, 500, 500], "relay", direct)?.weak).toBe(true);
  });

  it("updates the diagnosis during a warning and clears stale warnings on a new path", () => {
    const weak = readings([500, 500, 500]);
    const both = updateConnectionQuality(weak, { route: "direct", rttMs: 500, screenSlow: true });
    expect(both).toMatchObject({ weak: true, cause: "both" });
    const screenOnly = updateConnectionQuality(both, { route: "direct", rttMs: 40, screenSlow: true });
    expect(screenOnly).toMatchObject({ weak: true, cause: "screen" });
    expect(readings([500], "relay", screenOnly)).toMatchObject({ weak: false, cause: null, consecutive: 1 });
  });
});
