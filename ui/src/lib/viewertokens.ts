// Pure helpers of the "Viewer tokens" block (Settings, Access): the wording of a key's state, the
// overlap choices of a rotation and the play links of a freshly signed test token.

import type { SigningKeyInfo } from './api-types';

/** The overlap choices of a key rotation: how long the old keys keep checking tokens. */
export const OVERLAPS: { key: string; label: string; seconds: number }[] = [
  { key: '1h', label: '1 hour', seconds: 3600 },
  { key: '1d', label: '1 day', seconds: 86400 },
  { key: '7d', label: '7 days', seconds: 7 * 86400 },
  { key: 'now', label: 'Immediately', seconds: 0 },
];

/** The default overlap of a rotation (1 day). */
export const DEFAULT_OVERLAP = '1d';

/** The lifetime choices of a test token. */
export const LIFETIMES: { seconds: number; label: string }[] = [
  { seconds: 300, label: '5 minutes' },
  { seconds: 3600, label: '1 hour' },
  { seconds: 86400, label: '1 day' },
  { seconds: 7 * 86400, label: '7 days' },
];

const dateFormat = new Intl.DateTimeFormat('en-GB', { day: '2-digit', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit' });

/** A Unix time in seconds as "03 Dec 2026, 14:05". */
export function unixText(seconds: number): string {
  return dateFormat.format(new Date(seconds * 1000));
}

/** The word in a key's state pill: "Signing", "Active", "Retiring until 04 Dec 2026, 14:05" or "Retired". */
export function keyStateText(key: Pick<SigningKeyInfo, 'state' | 'retire_at'>): string {
  switch (key.state) {
    case 'signing':
      return 'Signing';
    case 'active':
      return 'Active';
    case 'retiring':
      return key.retire_at ? `Retiring until ${unixText(key.retire_at)}` : 'Retiring';
    case 'retired':
      return 'Retired';
  }
}

/** Whether a key may be removed: only one that no longer signs (and the backend keeps at least one key). */
export function canRemoveKey(key: Pick<SigningKeyInfo, 'state'>, keyCount: number): boolean {
  return key.state !== 'signing' && keyCount > 1;
}

/** Algorithm label of a key ("HS256" or "Ed25519"). */
export function algText(alg: string): string {
  return alg === 'ed25519' ? 'Ed25519' : 'HS256';
}

export interface PlayLink {
  label: string;
  url: string;
  /** Short remark ("only when the stream has an HLS output"). */
  note?: string;
}

/** The play links of a token for one stream, relative to `origin` (for example `https://tv.example.com`). */
export function playLinks(origin: string, stream: string, token: string): PlayLink[] {
  if (stream === '') return [];
  const id = encodeURIComponent(stream);
  const t = encodeURIComponent(token);
  return [
    { label: 'HTTP-TS', url: `${origin}/play/${id}?token=${t}` },
    { label: 'HLS', url: `${origin}/hls/${id}/index.m3u8?token=${t}`, note: 'Only works when the stream has an HLS output.' },
  ];
}

/** The address of a backend's JWKS. */
export function jwksUrl(origin: string, backend: string): string {
  return `${origin}/api/v1/access/signed/${encodeURIComponent(backend)}/jwks`;
}

/** Whether the backend has an Ed25519 key that checks tokens (so a JWKS has something to list). */
export function hasPublicKeys(keys: Pick<SigningKeyInfo, 'alg' | 'state'>[]): boolean {
  return keys.some((k) => k.alg === 'ed25519' && k.state !== 'retired');
}
