// Pairing and secret rotation (task 18.6): the shapes the pairing endpoints answer and the small
// pure helpers the dialogs use (expiry countdown, prefilled addresses, the rotation stepper).
// No imports: the unit tests load this file too.

/** What a join code is for. */
export type CodeKind = 'cluster' | 'link';
export type CodeState = 'pending' | 'used' | 'revoked' | 'expired';

/** `POST /cluster/join-codes` and `POST /link/join-codes`: the code is shown once. */
export interface CreatedCode {
  code: string;
  id: string;
  kind: CodeKind;
  target: string;
  expires_ms: number;
  url: string;
  /** Certificate fingerprint of this server (`AA:BB:..`); null on plain http. */
  fingerprint: string | null;
}

/** One row of `GET /pairing/codes`. */
export interface CodeRow {
  id: string;
  kind: CodeKind;
  target: string;
  state: CodeState;
  created_ms: number;
  expires_ms: number;
  created_by: string;
  closed_ms?: number | null;
  note?: string | null;
  insecure?: boolean;
}

export const CLUSTER_ROLES = ['controller', 'ingest', 'transcode', 'dvr', 'origin', 'deliver', 'balancer'] as const;
export type ClusterRoleName = (typeof CLUSTER_ROLES)[number];

export const ROLE_TEXT: Record<ClusterRoleName, string> = {
  controller: 'Controller',
  ingest: 'Ingest',
  transcode: 'Transcode',
  dvr: 'Archive',
  origin: 'Origin',
  deliver: 'Deliver',
  balancer: 'Balancer',
};

/** How long a code stays valid: the choices of the dialogs. */
export const EXPIRY_CHOICES: { seconds: number; label: string; short: string }[] = [
  { seconds: 900, label: '15 minutes', short: '15 min' },
  { seconds: 3600, label: '1 hour', short: '1 hour' },
  { seconds: 86400, label: '24 hours', short: '1 day' },
];

/** `1 min 5 s`, `12 s`, `1 h 2 min`: the time left until `expiresMs`; `Expired` once it is over. */
export function countdown(expiresMs: number, nowMs: number): string {
  const left = Math.floor((expiresMs - nowMs) / 1000);
  if (left <= 0) return 'Expired';
  if (left < 60) return `${left} s`;
  if (left < 3600) {
    const m = Math.floor(left / 60);
    const s = left % 60;
    return s === 0 ? `${m} min` : `${m} min ${s} s`;
  }
  const h = Math.floor(left / 3600);
  const m = Math.floor((left % 3600) / 60);
  return m === 0 ? `${h} h` : `${h} h ${m} min`;
}

export const CODE_STATE_TEXT: Record<CodeState, string> = {
  pending: 'Waiting',
  used: 'Used',
  revoked: 'Revoked',
  expired: 'Expired',
};

/** The state to show: a pending code whose time is over reads as expired before the server says so. */
export function shownState(row: Pick<CodeRow, 'state' | 'expires_ms'>, nowMs: number): CodeState {
  return row.state === 'pending' && row.expires_ms <= nowMs ? 'expired' : row.state;
}

/** What a pasted join code says about itself (read in the browser; the server still checks it). */
export interface CodeInfo {
  kind: CodeKind;
  /** The node id (cluster) or the peer id (link) the code hands to this server. */
  target: string;
  /** Base address of the server that made the code. */
  url: string;
  expiresMs: number;
  /** The code carries the certificate fingerprint of that server. */
  pinned: boolean;
}

export type CodeReading = { ok: true; info: CodeInfo } | { ok: false; problem: string };

export const CODE_PREFIX = 'gmj1-';

/**
 * Reads the kind and the target out of a join code: `gmj1-` and URL-safe base64 of version, kind
 * (1 cluster, 2 link), flags, 8 byte id, 20 byte token, 8 byte expiry, optional 32 byte
 * fingerprint, the target and the address (each with a length byte), and a 4 byte checksum.
 * The checksum is left to the server; here only the shape is checked.
 */
export function readCode(text: string): CodeReading {
  const compact = text.replace(/\s+/g, '');
  if (compact === '') return { ok: false, problem: 'Paste the join code first.' };
  if (!compact.startsWith(CODE_PREFIX)) return { ok: false, problem: `This is not a join code. A join code starts with ${CODE_PREFIX}` };
  const damaged: CodeReading = { ok: false, problem: 'This join code looks damaged. Copy it again, whole.' };
  let bytes: Uint8Array;
  try {
    const body = compact.slice(CODE_PREFIX.length).replace(/-/g, '+').replace(/_/g, '/');
    const bin = atob(body + '='.repeat((4 - (body.length % 4)) % 4));
    bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
  } catch {
    return damaged;
  }
  if (bytes.length < 40) return damaged;
  if (bytes[0] !== 1) return { ok: false, problem: 'This join code was made by a newer version of gammity.' };
  const kind: CodeKind | null = bytes[1] === 1 ? 'cluster' : bytes[1] === 2 ? 'link' : null;
  if (!kind) return damaged;
  const pinned = (bytes[2] & 1) === 1;
  let at = 3 + 8 + 20;
  let expiry = 0;
  for (let i = 0; i < 8; i++) expiry = expiry * 256 + bytes[at + i];
  at += 8;
  if (pinned) at += 32;
  const text8 = new TextDecoder();
  const take = (): string | null => {
    const n = bytes[at];
    if (n === undefined || at + 1 + n > bytes.length - 4) return null;
    const out = text8.decode(bytes.slice(at + 1, at + 1 + n));
    at += 1 + n;
    return out;
  };
  const target = take();
  const url = take();
  if (target === null || url === null) return damaged;
  return { ok: true, info: { kind, target, url, expiresMs: expiry * 1000, pinned } };
}

/** The one line that says what the code will do, for the Connect dialog. */
export function codeSummary(info: CodeInfo): string {
  return info.kind === 'cluster'
    ? `This server joins the cluster at ${info.url} as the node "${info.target}".`
    : `This server will read streams from ${info.url} (a link upstream) and is known there as "${info.target}".`;
}

interface ListenerLike {
  bind?: string;
  roles?: string[] | null;
}

/** The port of the first listener that serves `role` (a listener without `roles` serves them all). */
export function listenerPort(listeners: ListenerLike[] | null | undefined, role: string): number | null {
  for (const l of listeners ?? []) {
    if (l.roles && !l.roles.includes(role)) continue;
    const port = /:(\d{1,5})$/.exec(String(l.bind ?? ''));
    if (port) return Number(port[1]);
  }
  return null;
}

/** True when a listener serves `role` (a listener without `roles` serves them all). */
export function hasListenerFor(listeners: ListenerLike[] | null | undefined, role: string): boolean {
  return listenerPort(listeners, role) !== null;
}

/**
 * The address another server would use to reach a listener of this one: the scheme and host of the
 * dashboard, with the port of the listener that has `role`. Empty when there is no such listener.
 */
export function prefillUrl(where: { protocol: string; hostname: string }, listeners: ListenerLike[] | null | undefined, role: string): string {
  const port = listenerPort(listeners, role);
  if (port === null) return '';
  const host = where.hostname.includes(':') && !where.hostname.startsWith('[') ? `[${where.hostname}]` : where.hostname;
  const scheme = where.protocol === 'https:' ? 'https' : 'http';
  return `${scheme}://${host}:${port}`;
}

/** One choice of "Reachable for the other server at". */
export interface AddressOption {
  url: string;
  label: string;
}

interface IfaceLike {
  name: string;
  ipv4: string[];
  loopback?: boolean;
  up?: boolean;
}

/**
 * The addresses this server may be reached at by another one: the address of the dashboard first
 * (the default), then every IPv4 address of an interface that is up, each with the port of the
 * listener that has `role` (the port of the dashboard when there is none).
 */
export function addressOptions(
  where: { protocol: string; hostname: string; port?: string },
  listeners: ListenerLike[] | null | undefined,
  role: string,
  ifaces: IfaceLike[] | null | undefined,
  /** The address this server advertises (`GET /link`): listed first, marked as the default. */
  advertised?: string | null,
): AddressOption[] {
  const scheme = where.protocol === 'https:' ? 'https' : 'http';
  const port = listenerPort(listeners, role) ?? (where.port ? Number(where.port) : null);
  const build = (host: string) => {
    const h = host.includes(':') && !host.startsWith('[') ? `[${host}]` : host;
    return `${scheme}://${h}${port !== null ? `:${port}` : ''}`;
  };
  const out: AddressOption[] = [];
  const seen = new Set<string>();
  const add = (url: string, label: string) => {
    if (seen.has(url)) return;
    seen.add(url);
    out.push({ url, label });
  };
  const named = new Map<string, string>();
  for (const i of ifaces ?? []) {
    if (i.loopback || i.up === false) continue;
    for (const ip of i.ipv4) named.set(build(ip), `${i.name} \u00b7 ${ip}`);
  }
  if (advertised) add(advertised, `${advertised.replace(/^https?:\/\//, '')} \u00b7 advertised (default)`);
  const dash = build(where.hostname);
  add(dash, named.get(dash) ?? `This dashboard's address \u00b7 ${where.hostname}`);
  for (const [url, label] of named) add(url, label);
  return out;
}

/**
 * The address the config says this server is reached at by the other one: `link.advertise` for
 * "link"; for "cluster" the `url` of this node in `cluster.nodes`. Null when the config names none
 * (or is an older server's, without the setting).
 */
export function advertisedAddress(config: unknown, role: 'link' | 'cluster'): string | null {
  const c = config as {
    link?: { advertise?: unknown } | null;
    cluster?: { id?: unknown; nodes?: { id?: unknown; url?: unknown }[] | null } | null;
  } | null;
  let found: unknown = null;
  if (role === 'link') found = c?.link?.advertise;
  else found = c?.cluster?.nodes?.find((n) => n.id === c.cluster?.id)?.url;
  return typeof found === 'string' && addressProblem(found) === null ? found.trim().replace(/\/$/, '') : null;
}

const REMEMBER_KEY = 'gammity.pairing-address.';

/** The address chosen last time for `role` ("link" or "cluster") in this browser, if any. */
export function rememberedAddress(role: string): string | null {
  try {
    const v = localStorage.getItem(REMEMBER_KEY + role);
    return v && addressProblem(v) === null ? v : null;
  } catch {
    return null;
  }
}

export function rememberAddress(role: string, url: string): void {
  try {
    if (addressProblem(url) === null) localStorage.setItem(REMEMBER_KEY + role, url.trim());
  } catch {
    // Not remembered; the dashboard's own address is the default next time.
  }
}

/** Whether `url` is a base address (`scheme://host:port`, no path); null when it is. The server decides about plain http. */
export function addressProblem(url: string): string | null {
  const text = url.trim();
  if (text === '') return 'Enter the address of this server.';
  let parsed: URL;
  try {
    parsed = new URL(text);
  } catch {
    return 'This is not an address. Use https://host:port.';
  }
  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') return 'Use an https:// address.';
  if (parsed.username || parsed.password) return 'Leave out the user name and password.';
  if ((parsed.pathname !== '/' && parsed.pathname !== '') || parsed.search || parsed.hash) return 'Give the address only: https://host:port, without a path.';
  return null;
}

/** The `http.listeners` of a raw config. */
export function listenersOf(config: unknown): ListenerLike[] {
  const http = (config as { http?: { listeners?: ListenerLike[] } } | null)?.http;
  return http?.listeners ?? [];
}

// ---- secret rotation -------------------------------------------------------------------------

export type RotationPhase = 'accept' | 'sign' | 'retire' | 'abort' | 'done' | 'aborted';
export type NodeStep = 'pending' | 'done' | 'failed' | 'skipped';

export interface RotationNode {
  state: NodeStep;
  error?: string | null;
  at_ms?: number | null;
  attempts: number;
}

export interface Rotation {
  id: string;
  hash: string;
  phase: RotationPhase;
  started_ms: number;
  phase_started_ms: number;
  finished_ms?: number | null;
  started_by?: string | null;
  nodes: Record<string, RotationNode>;
  skipped: string[];
}

/** `GET /cluster/secret/rotation`. */
export interface RotationView {
  rotation: Rotation | null;
  can_start: boolean;
  blocked: string | null;
  can_force: boolean;
  can_abort: boolean;
  local: 'single' | 'accepting' | 'retiring';
  /** A leftover `next_secret`/`previous_secret` here that no rotation of this node explains. */
  can_reset?: boolean;
  /** The controller, where rotations are started. */
  controller?: string | null;
}

/** The three steps of a rotation, in order. */
export const ROTATION_STEPS = [
  { key: 'accept', label: 'Accept', text: 'Every node learns the new secret and accepts both.' },
  { key: 'sign', label: 'Sign', text: 'Every node signs with the new secret.' },
  { key: 'retire', label: 'Retire', text: 'Every node forgets the old secret.' },
] as const;

export type StepState = 'done' | 'current' | 'todo' | 'stopped';

/** The state of each step of the stepper for the phase of a rotation. */
export function stepStates(phase: RotationPhase | null): { key: string; label: string; text: string; state: StepState }[] {
  const order = ['accept', 'sign', 'retire'];
  return ROTATION_STEPS.map((s, i) => {
    let state: StepState = 'todo';
    if (phase === 'done') state = 'done';
    else if (phase === 'aborted' || phase === 'abort') state = order.indexOf(s.key) === 0 ? 'stopped' : 'todo';
    else if (phase !== null) {
      const at = order.indexOf(phase);
      state = i < at ? 'done' : i === at ? 'current' : 'todo';
    }
    return { ...s, state };
  });
}

/** Whether a rotation is still running (the page polls while this is true). */
export function rotationActive(view: RotationView | null): boolean {
  const p = view?.rotation?.phase;
  return p === 'accept' || p === 'sign' || p === 'retire' || p === 'abort';
}

export const PHASE_TEXT: Record<RotationPhase, string> = {
  accept: 'Step 1 of 3: nodes accept the new secret',
  sign: 'Step 2 of 3: nodes sign with the new secret',
  retire: 'Step 3 of 3: nodes forget the old secret',
  abort: 'Stopping: nodes go back to the old secret',
  done: 'Finished',
  aborted: 'Stopped',
};

export const NODE_STEP_TEXT: Record<NodeStep, string> = {
  pending: 'Waiting',
  done: 'Done',
  failed: 'Failed, retrying',
  skipped: 'Skipped',
};

/** The sentence that says what this node's own secret setup is. */
export const LOCAL_TEXT: Record<RotationView['local'], string> = {
  single: 'This node uses one secret.',
  accepting: 'This node accepts the old and the new secret.',
  retiring: 'This node is retiring the old secret.',
};

/** True when `url` points at this machine itself (localhost, 127.x, ::1): another server cannot reach that. */
export function isLoopbackUrl(url: string): boolean {
  try {
    const host = new URL(url.trim()).hostname.toLowerCase().replace(/^\[|\]$/g, '');
    return host === 'localhost' || host.endsWith('.localhost') || host === '::1' || /^127\.\d+\.\d+\.\d+$/.test(host);
  } catch {
    return false;
  }
}
