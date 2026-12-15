import type { HostGroup, HostProfile } from "./types";
import { fuzzyMatch } from "./util";

// Match the saved-target lookup without conflating scoped or non-ASCII addresses.
export function normalizeQuickAddress(address: string): string {
  return address.trim().replace(/\.+$/, "").replace(/[A-Z]/g, c => c.toLowerCase());
}

export function quickHostIndex(hosts: HostProfile[]) {
  const byId = new Map<string, HostProfile>();
  const byAddress = new Map<string, HostProfile[]>();
  const endpoints = new Set<string>();
  const rows = hosts.map(host => {
    const key = normalizeQuickAddress(host.address);
    const entries = byAddress.get(key);
    if (entries) entries.push(host);
    else byAddress.set(key, [host]);
    byId.set(host.id, host);
    endpoints.add(`${key}:${host.port}`);
    return { host, text: `${host.friendlyName} ${host.address}` };
  });
  return { byId, byAddress, endpoints, rows };
}

/** Keep a bounded, stable ranking rather than allocating and sorting all matches. */
export function topHosts(rows: ReturnType<typeof quickHostIndex>["rows"], query: string, exclude: string | undefined, limit: number) {
  const best: { host: HostProfile; score: number }[] = [];
  if (limit <= 0) return best;
  for (const row of rows) {
    if (row.host.id === exclude) continue;
    const match = fuzzyMatch(query, row.text);
    if (!match || (best.length === limit && match.score <= best[limit - 1].score)) continue;
    let at = best.length;
    while (at && best[at - 1].score < match.score) at--;
    best.splice(at, 0, { host: row.host, score: match.score });
    if (best.length > limit) best.pop();
  }
  return best;
}

// The library needs a yes/no subsequence match. Avoid scoring and collecting
// positions for every row, and build the searchable text only on first use.
export function libraryMatcher(groups: HostGroup[], tags: { id: string; name: string }[]) {
  const groupNames = new Map(groups.map(g => [g.id, g.name]));
  const tagNames = new Map(tags.map(t => [t.id, t.name]));
  const fields = new WeakMap<HostProfile, string>();
  return (text: string) => {
    const query = text.toLowerCase();
    return (host: HostProfile) => {
      let line = fields.get(host);
      if (line === undefined) {
        line = `${host.friendlyName} ${host.address} ${host.id} ${host.protocol} ${groupNames.get(host.groupId ?? "") ?? ""} ${host.tags.map(t => tagNames.get(t) ?? "").join(" ")}`.toLowerCase();
        fields.set(host, line);
      }
      let position = 0;
      for (let i = 0; i < query.length; i++) {
        const at = line.indexOf(query[i], position);
        if (at < 0) return false;
        position = at + 1;
      }
      return true;
    };
  };
}

export function mostRecentProfile(hosts: HostProfile[]): HostProfile | undefined {
  let latest: HostProfile | undefined;
  for (const host of hosts) {
    if ((host.lastConnected ?? 0) > (latest?.lastConnected ?? 0)) latest = host;
  }
  return latest;
}
