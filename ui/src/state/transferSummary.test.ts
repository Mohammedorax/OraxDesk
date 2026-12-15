import { expect, it } from "vitest";
import { trackTransfer } from "./transferSummary";

it("separates same-named transfer IDs across windows and strips file metadata", () => {
  const event = { type: "started", sessionId: "s1", id: "job", name: "private.txt" } as const;
  const first = trackTransfer([], event, 0);
  expect(trackTransfer(first, event, 10)).toBe(first);
  expect(trackTransfer(first, { ...event, type: "progress" }, 50)).toBe(first);
  const both = trackTransfer(first, { ...event, sessionId: "s2" }, 100);
  expect(both).toHaveLength(2);
  expect(JSON.stringify(both)).not.toContain("private");
  const one = trackTransfer(both, { ...event, type: "completed" }, 110);
  expect(one.map(r => r.sessionId)).toEqual(["s2"]);
  expect(trackTransfer(one, { ...event, sessionId: "s2", type: "cancelled" }, 120)).toEqual([]);
});

it.each(["failed", "interrupted", "destination-conflict"] as const)("limits %s messages to 30 seconds", type => {
  const event = { type, sessionId: "s", id: "job", error: "private path" };
  const issue = trackTransfer([], event, 100);
  expect(issue).toEqual([{ sessionId: "s", id: "job", failedUntil: 30100 }]);
  expect(trackTransfer(issue, { ...event, type: "restarted" }, 500)[0].failedUntil).toBeNull();
});
