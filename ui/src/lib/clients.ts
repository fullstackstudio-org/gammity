// Known clients (`settings.known_clients`): naming the machines that pull streams. The pure parts
// the dashboard needs: the same address and name checks as the server (so a mistake shows while
// typing, not after Save), and the label a session gets in the lists. Type-only imports, so the
// unit tests load this file as it is.

import type { Issue } from './schema';

export const MAX_KNOWN_CLIENTS = 256;
export const MAX_CLIENT_MATCHES = 64;
export const MAX_CLIENT_NAME = 64;
export const MAX_CLIENT_DESCRIPTION = 256;
export const MAX_CLIENT_PATTERNS = 32;
export const MAX_CLIENT_PATTERN = 128;
export const MAX_KNOWN_PLAYERS = 256;

function isIPv4(text: string): boolean {
  const parts = text.split('.');
  return parts.length === 4 && parts.every((p) => /^(0|[1-9]\d{0,2})$/.test(p) && Number(p) <= 255);
}

function isIPv6(text: string): boolean {
  if (!/^[0-9a-fA-F:.]+$/.test(text) || !text.includes(':')) return false;
  let groups = text;
  let extra = 0;
  // An IPv4 tail (::ffff:192.0.2.7) stands for two groups.
  const last = text.slice(text.lastIndexOf(':') + 1);
  if (last.includes('.')) {
    if (!isIPv4(last)) return false;
    groups = text.slice(0, text.lastIndexOf(':') + 1) + '0';
    extra = 1;
  }
  const halves = groups.split('::');
  if (halves.length > 2) return false;
  const list = (h: string) => (h === '' ? [] : h.split(':'));
  const all = halves.flatMap(list);
  if (!all.every((g) => /^[0-9a-fA-F]{1,4}$/.test(g))) return false;
  const count = all.length + extra;
  return halves.length === 2 ? count < 8 : count === 8;
}

/** Whether `text` is an IPv4 or IPv6 address, or such an address with a `/prefix` (a network). */
export function isNetwork(text: string): boolean {
  const [addr, prefix, ...rest] = text.trim().split('/');
  if (rest.length > 0) return false;
  const v4 = isIPv4(addr);
  if (!v4 && !isIPv6(addr)) return false;
  if (prefix === undefined) return true;
  return /^\d{1,3}$/.test(prefix) && Number(prefix) <= (v4 ? 32 : 128);
}

/** The problems of a list of addresses or networks at `path`: too many, and each one that is not an address. */
function addressIssues(nets: unknown[], path: string, noun: string): Issue[] {
  const out: Issue[] = [];
  if (nets.length > MAX_CLIENT_MATCHES) out.push({ path, message: `At most ${MAX_CLIENT_MATCHES} addresses or networks per ${noun}.` });
  // One message at the list of addresses (the field shows problems at its own path), naming each
  // address that is wrong.
  const bad = nets.filter((net) => typeof net !== 'string' || !isNetwork(net)).map((net) => `"${String(net)}"`);
  if (bad.length > 0) {
    out.push({
      path,
      message: `${bad.join(', ')} ${bad.length === 1 ? 'is' : 'are'} not ${bad.length === 1 ? 'an IP address or network' : 'IP addresses or networks'}. Use 172.30.8.20, 192.168.30.0/28 or 2001:db8::/48.`,
    });
  }
  return out;
}

/** The problems of a list of user agent texts at `path`: too many, empty, too long or on several lines. */
function agentIssues(agents: unknown[], path: string): Issue[] {
  const out: Issue[] = [];
  if (agents.length > MAX_CLIENT_PATTERNS) out.push({ path, message: `At most ${MAX_CLIENT_PATTERNS} user agent texts.` });
  const bad = agents.some((a) => typeof a !== 'string' || a.trim() === '' || a.length > MAX_CLIENT_PATTERN || /[\u0000-\u001f]/.test(a));
  if (bad) out.push({ path, message: `Each user agent text is 1 to ${MAX_CLIENT_PATTERN} characters on one line.` });
  return out;
}

/**
 * The problems of a `settings.known_players` list: an entry needs a user agent text or an address
 * (checked as the server does). `base` is the path of the settings object.
 */
export function knownPlayerIssues(list: unknown, base = 'settings'): Issue[] {
  const out: Issue[] = [];
  if (!Array.isArray(list)) return out;
  const at = `${base}.known_players`;
  if (list.length > MAX_KNOWN_PLAYERS) out.push({ path: at, message: `At most ${MAX_KNOWN_PLAYERS} known players are allowed.` });
  list.forEach((row: ClientRow, i) => {
    const here = `${at}[${i}]`;
    const nets = Array.isArray(row?.addresses) ? (row.addresses as unknown[]) : [];
    const agents = Array.isArray(row?.user_agent) ? (row.user_agent as unknown[]) : [];
    if (nets.length === 0 && agents.length === 0) out.push({ path: `${here}.user_agent`, message: 'Add a user agent text, or an IP address or network.' });
    out.push(...addressIssues(nets, `${here}.addresses`, 'player'));
    out.push(...agentIssues(agents, `${here}.user_agent`));
  });
  return out;
}

interface ClientRow {
  name?: unknown;
  match?: unknown;
  user_agents?: unknown;
  addresses?: unknown;
  user_agent?: unknown;
  description?: unknown;
}

/**
 * The problems of a `settings.known_clients` list, at the paths the server uses
 * (`settings.known_clients[0].match`; an address that is wrong is named in the message). `base` is the path of the settings object.
 */
export function knownClientIssues(list: unknown, base = 'settings'): Issue[] {
  const out: Issue[] = [];
  if (!Array.isArray(list)) return out;
  const at = `${base}.known_clients`;
  if (list.length > MAX_KNOWN_CLIENTS) out.push({ path: at, message: `At most ${MAX_KNOWN_CLIENTS} known clients are allowed.` });
  const seen = new Map<string, number>();
  list.forEach((row: ClientRow, i) => {
    const here = `${at}[${i}]`;
    const name = typeof row?.name === 'string' ? row.name : '';
    if (name.trim() === '') out.push({ path: `${here}.name`, message: 'Give the client a name.' });
    else if (name.length > MAX_CLIENT_NAME || /[\u0000-\u001f]/.test(name)) {
      out.push({ path: `${here}.name`, message: `Use 1 to ${MAX_CLIENT_NAME} characters on one line.` });
    } else if (name !== name.trim()) out.push({ path: `${here}.name`, message: 'The name must not start or end with a space.' });
    else if (seen.has(name)) out.push({ path: `${here}.name`, message: `"${name}" is already used by the client above. Names must be unique.` });
    else seen.set(name, i);
    const nets = Array.isArray(row?.match) ? (row.match as unknown[]) : [];
    const agents = Array.isArray(row?.user_agents) ? (row.user_agents as unknown[]) : [];
    if (nets.length === 0 && agents.length === 0) out.push({ path: `${here}.match`, message: 'Add an IP address or network, or a user agent text.' });
    out.push(...addressIssues(nets, `${here}.match`, 'client'));
    out.push(...agentIssues(agents, `${here}.user_agents`));
    if (typeof row?.description === 'string' && row.description.length > MAX_CLIENT_DESCRIPTION) {
      out.push({ path: `${here}.description`, message: `At most ${MAX_CLIENT_DESCRIPTION} characters.` });
    }
  });
  return out;
}

export interface Labelled {
  client?: string | null;
  client_claimed?: string | null;
  user?: string | null;
  ip?: string | null;
  remote?: string | null;
}

/**
 * What the Client column of a session shows: the known client, else the user or token name, else
 * the name the client claims for itself (never checked, so shown as claimed), else the address.
 * `kind` says which one it was, so the list can set a name apart from a bare address.
 */
export function clientLabel(s: Labelled): { text: string; kind: 'client' | 'user' | 'claimed' | 'ip' | 'none' } {
  if (s.client) return { text: s.client, kind: 'client' };
  if (s.user) return { text: s.user, kind: 'user' };
  if (s.client_claimed) return { text: s.client_claimed, kind: 'claimed' };
  const ip = s.ip ?? s.remote;
  if (ip) return { text: ip, kind: 'ip' };
  return { text: '-', kind: 'none' };
}

/** Whether a session is the one of client `name`: a known client or a claimed name. */
export const isClient = (s: Labelled, name: string) => s.client === name || s.client_claimed === name;

/** The client names (known, or claimed) in a list of sessions, with how many sessions each has. */
export function clientCounts(list: Labelled[]): [string, number][] {
  const counts = new Map<string, number>();
  for (const s of list) {
    for (const name of new Set([s.client, s.client_claimed])) if (name) counts.set(name, (counts.get(name) ?? 0) + 1);
  }
  return [...counts.entries()].sort((a, b) => a[0].localeCompare(b[0]));
}
