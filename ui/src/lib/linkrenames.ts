// Stream renames on the gammity link. When a stream is renamed, the other servers that pull it
// (link peers and cluster nodes) follow by themselves; meanwhile the old id stays reachable for
// them. The rename plan names those servers (`link_followers`), and `GET /link/renames` shows
// the aliases of this server's streams and what this server followed of its upstreams.
//
// No imports: the unit tests load this file too.

/** A server that follows a rename (in the plan of a stream rename). */
export interface LinkFollower {
  server: string;
  kind: 'peer' | 'node';
  /** `follows` in a plan, `pending` in the answer of the rename itself. */
  state: 'follows' | 'pending';
}

/** A server that depends on an old id. */
export interface AliasDependent {
  kind: 'peer' | 'node';
  followed_ms?: number;
  alias_used_ms?: number;
}

/** An old stream id that still reaches the renamed stream. */
export interface LinkAlias {
  from: string;
  to: string;
  at_ms: number;
  until_ms: number;
  dependents: Record<string, AliasDependent>;
}

/** The answer of `GET /link/renames`. */
export interface LinkRenames {
  aliases: LinkAlias[];
  followed: { at_ms: number; place: string; provider: string; from: string; to: string }[];
  pending: { place: string; provider: string; from: string; to: string; reason: string }[];
}

/** The servers of the plan of a rename (none for a plan without them, or an older server). */
export function followersOf(plan: unknown): LinkFollower[] {
  const list = (plan as { link_followers?: unknown } | null)?.link_followers;
  return Array.isArray(list) ? (list as LinkFollower[]) : [];
}

const kindWord = (kind: string): string => (kind === 'node' ? 'cluster node' : 'link peer');

/** "b (link peer) and node-2 (cluster node)". */
export function serverList(followers: { server: string; kind: string }[]): string {
  const named = followers.map((f) => `${f.server} (${kindWord(f.kind)})`);
  if (named.length <= 1) return named.join('');
  return `${named.slice(0, -1).join(', ')} and ${named[named.length - 1]}`;
}

/** The sentence of a rename review that names the servers that follow. */
export function followersSentence(followers: LinkFollower[]): string {
  if (followers.length === 0) return '';
  const one = followers.length === 1;
  return `${serverList(followers)} ${one ? 'pulls' : 'pull'} this stream over the link and ${one ? 'follows' : 'follow'} the new id by ${one ? 'itself' : 'themselves'}. The old id keeps working for ${one ? 'it' : 'them'} until ${one ? 'it has' : 'they have'} followed (at most 24 hours).`;
}

/** Who followed an alias and who has not yet: `{ followed: [...], pending: [...] }`. */
export function aliasProgress(alias: LinkAlias): { followed: string[]; pending: string[] } {
  const followed: string[] = [];
  const pending: string[] = [];
  for (const [server, d] of Object.entries(alias.dependents ?? {})) {
    (d.followed_ms ? followed : pending).push(server);
  }
  return { followed: followed.sort(), pending: pending.sort() };
}
