// Pure helpers for the secrets a config write generated (`data.generated` of `PUT /config`,
// task 18.6).

export interface GeneratedSecret {
  path: string;
  secret: string;
}

/** The `generated` list of a write answer, when it has one. */
export function generatedOf(data: unknown): GeneratedSecret[] {
  if (!data || typeof data !== 'object') return [];
  const list = (data as { generated?: unknown }).generated;
  if (!Array.isArray(list)) return [];
  return list.filter(
    (g): g is GeneratedSecret =>
      !!g && typeof g === 'object' && typeof (g as GeneratedSecret).path === 'string' && typeof (g as GeneratedSecret).secret === 'string',
  );
}

/** A readable name for a config path: `link.peers[2].key` -> `Key of link peer 3`. */
export function generatedLabel(path: string): string {
  const peer = /^link\.peers\[(\d+)\]\.key$/.exec(path);
  if (peer) return `Key of link peer ${Number(peer[1]) + 1}`;
  if (path === 'cluster.secret') return 'Cluster secret';
  return path;
}
