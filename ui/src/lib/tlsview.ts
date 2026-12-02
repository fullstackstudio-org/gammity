// Pure helpers of the TLS settings and the listener reconnect dialog (no Svelte, so the unit
// tests run them directly): where to reconnect after a listener change, the words for a
// certificate's expiry, and how uploaded files travel (base64 in JSON).

/** A listener of a change that waits for confirmation (`listener_change` of a config write). */
export interface ChangeListener {
  bind: string;
  tls: boolean;
  ui: boolean;
  api: boolean;
}

/** `listener_change` of a config write, and `GET /config/listeners/pending`. */
export interface ListenerChange {
  token: string;
  expires_in_ms: number;
  expires_at_ms: number;
  listeners: ChangeListener[];
  from: string;
  confirmable_here: boolean;
}

/** The query parameter of the confirmation link. */
export const CONFIRM_PARAM = 'listener_confirm';

/** Splits `host:port` (IPv6 in brackets) into its parts. */
export function splitBind(bind: string): { host: string; port: string } {
  const m = /^\[(.+)\]:(\d+)$/.exec(bind);
  if (m) return { host: m[1], port: m[2] };
  const i = bind.lastIndexOf(':');
  return i < 0 ? { host: bind, port: '' } : { host: bind.slice(0, i), port: bind.slice(i + 1) };
}

function unspecified(host: string): boolean {
  return host === '0.0.0.0' || host === '::' || host === '';
}

/**
 * The addresses to reconnect on: the new listeners that serve the dashboard, with the host the
 * browser uses now when a listener binds every address. Each link carries the confirmation token.
 */
export function reconnectUrls(change: ListenerChange, here: { hostname: string }): { bind: string; url: string }[] {
  return change.listeners
    .filter((l) => l.ui)
    .map((l) => {
      const { host, port } = splitBind(l.bind);
      let name = unspecified(host) ? here.hostname : host;
      if (name.includes(':') && !name.startsWith('[')) name = `[${name}]`;
      const scheme = l.tls ? 'https' : 'http';
      const url = `${scheme}://${name}${port ? `:${port}` : ''}/#/settings/tls?${CONFIRM_PARAM}=${encodeURIComponent(change.token)}`;
      return { bind: l.bind, url };
    });
}

/** The confirmation token in a hash route such as `#/settings/tls?listener_confirm=abc`. */
export function tokenFromHash(hash: string): string | null {
  const q = hash.indexOf('?');
  if (q < 0) return null;
  const value = new URLSearchParams(hash.slice(q + 1)).get(CONFIRM_PARAM);
  return value && /^[0-9a-f]{8,64}$/.test(value) ? value : null;
}

/** The hash route without the confirmation parameter. */
export function hashWithoutToken(hash: string): string {
  const q = hash.indexOf('?');
  if (q < 0) return hash;
  const params = new URLSearchParams(hash.slice(q + 1));
  params.delete(CONFIRM_PARAM);
  const rest = params.toString();
  return rest ? `${hash.slice(0, q)}?${rest}` : hash.slice(0, q);
}

/** Whole seconds left until `expiresAtMs`, never negative. */
export function secondsLeft(expiresAtMs: number, nowMs: number): number {
  return Math.max(0, Math.ceil((expiresAtMs - nowMs) / 1000));
}

/** Words for a certificate's remaining validity, and how serious it is. */
export function expiryWords(daysLeft: number, warnDays: number): { text: string; tone: 'ok' | 'warn' | 'bad' } {
  if (daysLeft < 0) return { text: `expired ${-daysLeft} ${-daysLeft === 1 ? 'day' : 'days'} ago`, tone: 'bad' };
  if (daysLeft === 0) return { text: 'expires today', tone: 'bad' };
  const text = `${daysLeft} ${daysLeft === 1 ? 'day' : 'days'} left`;
  return { text, tone: daysLeft < warnDays ? 'warn' : 'ok' };
}

/** What an uploaded item is, in words. */
export const ITEM_WORDS: Record<string, string> = {
  leaf: 'Server certificate',
  intermediate: 'Intermediate certificate',
  root: 'Root certificate (not sent)',
  unrelated: 'Unrelated certificate (left out)',
  private_key: 'Private key',
  pkcs12: 'PKCS#12 / PFX archive',
};

/** Whether a file name looks like a PKCS#12 archive (the password field is shown then). */
export function looksLikePkcs12(name: string): boolean {
  return /\.(p12|pfx)$/i.test(name);
}

/** Bytes as base64 (standard alphabet, padded). */
export function toBase64(bytes: Uint8Array): string {
  let binary = '';
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

/** Splits a comma or space separated list of domains. */
export function splitDomains(text: string): string[] {
  const out: string[] = [];
  for (const part of text.split(/[\s,]+/)) {
    const d = part.trim().toLowerCase().replace(/\.$/, '');
    if (d && !out.includes(d)) out.push(d);
  }
  return out;
}
