import { describe, expect, it } from "vitest";
import { sessionReport } from "./sessionReport";
import { updateConnectionQuality } from "./connectionQuality";
import { firstPictureStages } from "./supportTiming";

describe("sessionReport", () => {
  it("separates initial dial phases without copying the attempt identifier", () => {
    const dial = { start: 100, resolved: 375, attemptId: "private-attempt" };
    const stages = firstPictureStages(dial, 2515, 2942, false);
    expect(stages).toEqual({ lookup: 275, setup: 2240, picture: 427, total: 2942 });
    const report = sessionReport({ protocol: "boundary", state: { state: "connected" },
      quality: null, stats: null, size: null, localOffline: false, stages });
    expect(report).toContain("Lookup complete to confirmation: 2240 ms");
    expect(report).toContain("Confirmation to first draw: 427 ms");
    expect(report).not.toContain(dial.attemptId);
    expect(firstPictureStages(dial, 2515, 2942, true)).toBeUndefined();
    expect(firstPictureStages(dial, 2515, null, false)).toBeUndefined();
    expect(firstPictureStages(dial, 250, 2942, false)).toBeUndefined();
    expect(firstPictureStages(dial, 2515, 2400, false)).toBeUndefined();
  });
  it("copies the last measurements and only recognized failure codes", () => {
    const text = sessionReport({
      protocol: "boundary",
      state: { state: "reconnecting", reason: "secret invite at 192.0.2.5", symbol: "timed-out", attempt: 1, next_retry_ms: 500 },
      quality: updateConnectionQuality(null, { route: "relay", rttMs: 287, receivedFps: 0.5, screenSlow: true }),
      stats: null,
      size: { w: 1280, h: 800 },
      localOffline: false,
    });
    expect(text).toContain("Measurements: last connected sample");
    expect(text).toContain("Route: relay");
    expect(text).toContain("RTT: 287 ms");
    expect(text).toContain("Received frames: 0.5 fps");
    expect(text).toContain("Received picture: 1280x800");
    expect(text).toContain("Failure code: timed-out");
    expect(text).not.toMatch(/secret invite|192\.0\.2\.5/);
  });

  it("limits support identifiers and local version to reviewed formats", () => {
    const data = { protocol: "rdp", state: { state: "connected" }, quality: null,
      stats: null, size: null, localOffline: false } as const;
    const report = sessionReport({ ...data,
      sessionId: "e4f72780-c1a4-404d-bdd3-b76555363e05", osVersion: "10.0.26100" });
    expect(report).toContain("Application: OraxDesk");
    expect(report).toContain("Local OS version: 10.0.26100");
    expect(report).toContain("Session reference: e4f72780");
    expect(report).not.toContain("-c1a4");
    expect(sessionReport({ ...data, sessionId: "private key", osVersion: "192.168.1.1" }))
      .not.toMatch(/private|192|reference|OS version/);
  });

  it("omits arbitrary symbols and does not copy the authentication method", () => {
    const data = { protocol: "vnc", quality: null, stats: null, size: null, localOffline: false } as const;
    expect(sessionReport({ ...data, state: {
      state: "disconnected", can_retry: true, reason: "invite code", symbol: "custom-secret",
    } })).not.toMatch(/invite code|custom-secret|Failure code/);
    expect(sessionReport({ ...data, state: { state: "authenticating", method: "credential text" } }))
      .not.toContain("credential text");
  });
});
