import { describe, expect, it } from "vitest";
import { emptyActivity, observe, seedActivity, type SupportEvent } from "./supportActivity";

const start = { type: "started", sessionId: "s", protocol: "boundary", profileId: null,
  address: "private.test", port: 0 } as const;
const state = (state: string, failed = false): SupportEvent =>
  ({ type: "state", sessionId: "s", state, failed });
const end = { type: "ended", sessionId: "s", durationS: 11 } as const;
const record = (...events: SupportEvent[]) =>
  events.reduce((activity, event, i) => observe(activity, event, 1000 * (i + 1)), emptyActivity);

describe("support activity", () => {
  it("does not equate opening, cancellation or a registry entry with success", () => {
    expect(record(start, end).recent[0].state).toBe("ended");
    expect(seedActivity(emptyActivity, [start], 5).live[0].state).toBe("open");
    expect(record(start, state("disconnected", true), end).recent[0].state).toBe("failed");
    expect(record(start, state("disconnected"), end).recent[0].state).toBe("ended");
  });
  it("keeps failure, recovery and successful establishment distinct", () => {
    const connected = state("connected");
    const retry = state("reconnecting");
    expect(record(start, connected, retry, end).recent[0].state).toBe("interrupted");
    expect(record(start, connected, state("disconnected", true), end).recent[0].state).toBe("interrupted");
    expect(record(start, connected, retry, connected, end).recent[0]).toMatchObject({
      connectedAt: 2000, endedAt: 5000, state: "established", durationS: 11,
    });
  });
  it("retains only safe identifiers and the latest reported path", () => {
    const route = { type: "route", sessionId: "s", route: "relay" } as const;
    const result = record(start, state("connected"), route,
      { ...start, type: "host-adopted", profileId: "h" }, end);
    expect(JSON.stringify(result)).not.toContain("private.test");
    expect(result.recent[0]).toMatchObject({ protocol: "boundary", route: "relay", profileId: "h" });
    expect(record(start, route, state("reconnecting")).live[0].route).toBeNull();
  });
  it("does not resurrect ended viewers or overwrite events with a late seed", () => {
    expect(seedActivity(record(start, end), [start], 8).live).toHaveLength(0);
    const active = record(start, state("authenticating"));
    expect(seedActivity(active, [{ ...start, state: "connected" }], 8).live[0].state).toBe("authenticating");
  });
  it("bounds history without dropping concurrent viewers or merging retries by host", () => {
    let activity = record({ ...start, sessionId: "other" });
    for (let i = 0; i < 120; i++) {
      activity = observe(observe(activity, start, i), end, i + 1);
    }
    expect(activity.recent.length).toBe(100);
    expect(activity.live.map(s => s.sessionId)).toEqual(["other"]);
  });
});
