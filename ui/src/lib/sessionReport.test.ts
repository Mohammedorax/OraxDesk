import { describe, expect, it } from "vitest";
import { sessionReport } from "./sessionReport";
import { updateConnectionQuality } from "./connectionQuality";

describe("sessionReport", () => {
  it("copies the last measurements and only recognized failure codes", () => {
    const text = sessionReport({
      protocol: "boundary",
      state: { state: "reconnecting", reason: "secret invite at 192.0.2.5", symbol: "timed-out", attempt: 1, next_retry_ms: 500 },
      quality: updateConnectionQuality(null, { route: "relay", rttMs: 287, receivedFps: 0.5, screenSlow: true }),
      stats: null,
      firstFrameMs: 1234.56,
      recoveryFrameMs: 2500.2,
      size: { w: 1280, h: 800 },
      localOffline: false,
    });
    expect(text).toContain("Measurements: last connected sample");
    expect(text).toContain("Route: relay");
    expect(text).toContain("RTT: 287 ms");
    expect(text).toContain("Connect to first framebuffer: 1235 ms");
    expect(text).toContain("Interruption to recovered framebuffer: 2500 ms");
    expect(text).toContain("Received frames: 0.5 fps");
    expect(text).toContain("Received picture: 1280x800");
    expect(text).toContain("Failure code: timed-out");
    expect(text).not.toMatch(/secret invite|192\.0\.2\.5/);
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
