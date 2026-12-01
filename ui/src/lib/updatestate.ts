// What the Updates block and the top-bar notice decide about updating: which of the updater's
// states the dashboard is in, and whether a release is an upgrade. No imports besides types: the
// unit tests load this file directly.
import type { ApiUpdateInfo, UpdateState } from './api-types';

/** Where the dashboard updater stands, each with exactly one next step for the person. */
export type UpdaterState =
  /** Not known yet (loading), or the person may not see it. */
  | 'unknown'
  /** The update helper is not on the host: run one command as root. */
  | 'no_helper'
  /** The helper is there, but updating from the dashboard is switched off. */
  | 'api_off'
  /** An admin can start the update. */
  | 'ready'
  /** An update is under way. */
  | 'running';

export function isFinal(state: UpdateState | string): boolean {
  return state === 'idle' || state === 'done' || state === 'rolled_back' || state === 'failed';
}

/** The state of the updater from `GET /system/update` `api`. */
export function updaterState(info: ApiUpdateInfo | undefined | null): UpdaterState {
  if (!info) return 'unknown';
  if (info.run && !isFinal(info.run.state)) return 'running';
  if (!info.helper) return 'no_helper';
  if (!info.enabled) return 'api_off';
  return 'ready';
}

/** The steps an update goes through, in order, with the words shown for them. */
export const STEPS: { state: UpdateState; label: string }[] = [
  { state: 'requested', label: 'Requested' },
  { state: 'downloading', label: 'Downloading' },
  { state: 'verifying', label: 'Checking the signature' },
  { state: 'installing', label: 'Installing' },
  { state: 'restarting', label: 'Restarting' },
];

export const STATE_TEXT: Record<string, string> = {
  idle: 'Idle',
  requested: 'Requested, waiting for the update helper',
  downloading: 'Downloading the release',
  verifying: 'Checking the signature and checksum',
  installing: 'Installing',
  restarting: 'Restarting gammity and waiting until it is healthy',
  done: 'Done',
  rolled_back: 'Rolled back to the previous version',
  failed: 'Failed',
};

interface Parsed {
  nums: [number, number, number];
  pre: string;
}

/** `v1.2.3`, `1.2.3` or `1.2.3-rc.1`; anything else is not a version. */
export function parseVersion(text: string | null | undefined): Parsed | null {
  const m = /^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/.exec((text ?? '').trim());
  if (!m) return null;
  return { nums: [Number(m[1]), Number(m[2]), Number(m[3])], pre: m[4] ?? '' };
}

/** Negative when `a` is older than `b`, 0 when equal, positive when newer; null when one is not a version. */
export function compareVersions(a: string | null | undefined, b: string | null | undefined): number | null {
  const x = parseVersion(a);
  const y = parseVersion(b);
  if (!x || !y) return null;
  for (let i = 0; i < 3; i++) if (x.nums[i] !== y.nums[i]) return x.nums[i] - y.nums[i];
  if (x.pre === y.pre) return 0;
  // A release is newer than its own pre-releases.
  if (x.pre === '') return 1;
  if (y.pre === '') return -1;
  return x.pre.localeCompare(y.pre, 'en', { numeric: true });
}

/**
 * Whether `latest` is strictly newer than `current`. A version this cannot read is never offered,
 * so the dashboard cannot start a downgrade by accident (the server refuses one as well).
 */
export function isUpgrade(latest: string | null | undefined, current: string | null | undefined): boolean {
  const c = compareVersions(latest, current);
  return c != null && c > 0;
}

/** `1.2.3` as `v1.2.3` (the tag form the API wants and the notice shows). */
export function tag(version: string): string {
  return version.startsWith('v') ? version : `v${version}`;
}
