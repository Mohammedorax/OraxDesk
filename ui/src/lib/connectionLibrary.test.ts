// @vitest-environment node
import { expect, it } from "vitest";
import { libraryMatcher, mostRecentProfile, quickHostIndex, topHosts } from "./connectionLibrary";
import { blankHostProfile, type HostProfile } from "./types";
import { fuzzyMatch } from "./util";

const groups = [{ id: "group", name: "مكتب", sort: 0, parentId: null }];
const tags = [{ id: "tag", name: "Sales" }];
function makeHosts(count: number) {
  return Array.from({ length: count }, (_, i) => ({
    ...blankHostProfile(i % 2 ? "ssh" : "rdp"), id: "id" + i,
    friendlyName: (i % 3 ? "Office " : "محطة ") + (i % 100),
    address: "PC-" + (i % 1000) + ".test", groupId: i % 2 ? "group" : null,
    tags: i % 3 ? ["tag"] : [], lastConnected: i === 5 ? 400 : null,
  }));
}

function previousMatches(hosts: HostProfile[], query: string) {
  const names = new Map(tags.map(t => [t.id, t.name]));
  const groupNames = new Map(groups.map(g => [g.id, g.name]));
  return hosts.filter(h => fuzzyMatch(query,
    `${h.friendlyName} ${h.address} ${h.id} ${h.protocol} ${groupNames.get(h.groupId ?? "") ?? ""} ${h.tags.map(t => names.get(t) ?? "").join(" ")}`,
  ));
}
function previousTop(hosts: HostProfile[], query: string) {
  return hosts.filter(h => h.id !== "id1")
    .map(h => ({ h, m: fuzzyMatch(query, `${h.friendlyName} ${h.address}`) }))
    .filter(x => x.m !== null)
    .sort((a, b) => b.m!.score - a.m!.score)
    .slice(0, 4).map(x => x.h);
}
const queries = ["O", "office 3", "مك", "محطة", "SaLes", "9", "PC-123", "rdp", "zzzzz"];
it("returns the original library results and stable best four suggestions", () => {
  const hosts = makeHosts(250);
  const match = libraryMatcher(groups, tags);
  const { rows } = quickHostIndex(hosts);
  for (const q of queries) {
    expect(hosts.filter(match(q))).toEqual(previousMatches(hosts, q));
    expect(topHosts(rows, q, "id1", 4).map(x => x.host)).toEqual(previousTop(hosts, q));
  }
});
it("preserves same-address alternatives and chooses only a previously opened host", () => {
  const hosts = makeHosts(7);
  hosts[1].address = "pc-0.test.";
  const index = quickHostIndex(hosts);
  expect(index.byAddress.get("pc-0.test")).toEqual(hosts.slice(0, 2));
  expect(index.byId.get("id3")).toBe(hosts[3]);
  expect(mostRecentProfile(hosts.slice(0, 3))).toBeUndefined();
  expect(mostRecentProfile(hosts)).toBe(hosts[5]);
});

it.runIf(import.meta.env.ORAX_SEARCH_BENCH === "1")("benchmarks the same library and suggestion queries", () => {
  const hosts = makeHosts(5000);
  const start = performance.now();
  const match = libraryMatcher(groups, tags);
  const { rows } = quickHostIndex(hosts);
  const setupMs = performance.now() - start;
  const before = (q: string) => previousMatches(hosts, q).length + previousTop(hosts, q).length;
  const after = (q: string) => hosts.filter(match(q)).length + topHosts(rows, q, "id1", 4).length;
  const samples = [[], []] as number[][];
  for (let pass = 0; pass < 12; pass++) {
    for (const q of queries) {
      const counts: number[] = [];
      for (const i of pass % 2 ? [0, 1] : [1, 0]) {
        const then = performance.now();
        counts[i] = (i ? after : before)(q);
        if (pass >= 2) samples[i].push(performance.now() - then);
      }
      expect(counts[0]).toBe(counts[1]);
    }
  }
  console.log("Search benchmark (ms)", { setupMs }, samples.map(values => {
    values.sort((a, b) => a - b);
    const p = (q: number) => values[Math.ceil(values.length * q) - 1];
    return { n: values.length, median: p(.5), p95: p(.95) };
  }));
}, 30000);
