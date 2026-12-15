import { expect, it } from "vitest";
import { archiveRows, combineHistory } from "./sessionArchive";
import type { SupportSession } from "./supportActivity";
import { indexGroups } from "../lib/sidebarGroups";

const now = Date.UTC(2026, 11, 14);
const row: SupportSession = {
  sessionId: "36fe0ec3-a9d8-4381-ba0d-b88201745ae0", profileId: "3f57be6c-bcc6-4b50-baeb-41f8fc751973",
  state: "established", startedAt: now - 3000, connectedAt: now - 2020, endedAt: now,
  protocol: "vnc", route: "direct", durationS: 2, established: true, failed: false,
};

it("archives only bounded explicit fields from closed sessions with opaque identifiers", () => {
  expect(archiveRows([null, { ...row, address: "internal.example", error: "private data" },
    row, { ...row, endedAt: null }, { ...row, endedAt: now - 31 * 86400000, connectedAt: null, startedAt: null },
    { ...row, profileId: null }, { ...row, profileId: "internal.example" }], now)).toEqual([row]);
  expect(archiveRows(Array.from({ length: 120 }, (_, i) => ({ ...row, endedAt: now - i })), now)).toHaveLength(100);
});
it("reconciles exact legacy overlaps one-to-one and keeps distinct attempts", () => {
  const stored = { ...row, state: "stored", connectedAt: now - 3000, endedAt: null };
  const failed = { ...row, established: false, failed: true, state: "failed" };
  expect(combineHistory([row], [stored, stored])).toEqual([row, stored]);
  expect(combineHistory([failed], [stored])).toEqual([failed, stored]);
  expect(combineHistory([row], [{ ...stored, protocol: "ssh" }])).toHaveLength(2);
});
it("orders groups and counts own and immediate child hosts including favorites", () => {
  const groups = ["a", "b", "c", "d"].map((id, i) => ({ id, name: id, parentId: [null, "a", "b", "a"][i], sort: 4-i }));
  const index = indexGroups(groups, [null, "a", "b", "c", "c"].map(groupId => ({ groupId, favorite: groupId === "c" })));
  expect(index.children.get("a")?.map(g => g.id)).toEqual(["d", "b"]);
  expect(index.counts.get("a")).toBe(2);
  expect(index.counts.get("b")).toBe(3);
  expect(index.favorites).toBe(2);
});
