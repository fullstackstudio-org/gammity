// The zones (location labels) of the cluster nodes, as the settings forms offer them.

type Row = Record<string, unknown>;

/** The zones the cluster nodes of `cfg` carry, with the nodes in each (sorted by name). */
export function zonesOf(cfg: unknown): { name: string; nodes: string[] }[] {
  const cluster = ((cfg ?? {}) as Row).cluster as Row | undefined;
  const nodes = Array.isArray(cluster?.nodes) ? (cluster.nodes as Row[]) : [];
  const by = new Map<string, string[]>();
  for (const n of nodes) {
    const zone = typeof n.zone === 'string' && n.zone !== '' ? n.zone : undefined;
    if (zone) by.set(zone, [...(by.get(zone) ?? []), typeof n.id === 'string' ? n.id : '?']);
  }
  return [...by.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([name, ns]) => ({ name, nodes: ns }));
}
