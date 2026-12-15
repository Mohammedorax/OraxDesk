import type { HostGroup, HostProfile } from "./types";

/** Match the library's group selection (members plus immediate children).
 * Build once per inventory change rather than scanning all hosts per row. */
export function indexGroups(groups: HostGroup[], hosts: Pick<HostProfile, "groupId" | "favorite">[]) {
  const parents = new Map<string, string | null>();
  const children = new Map<string | null, HostGroup[]>();
  for (const group of groups) {
    parents.set(group.id, group.parentId);
    const list = children.get(group.parentId);
    if (list) list.push(group);
    else children.set(group.parentId, [group]);
  }
  for (const list of children.values()) list.sort((a, b) => a.sort - b.sort);
  const counts = new Map<string, number>();
  let favorites = 0;
  for (const h of hosts) {
    if (h.favorite) favorites++;
    if (!h.groupId) continue;
    counts.set(h.groupId, (counts.get(h.groupId) ?? 0) + 1);
    const parent = parents.get(h.groupId);
    if (parent) counts.set(parent, (counts.get(parent) ?? 0) + 1);
  }
  return { children, counts, favorites };
}
