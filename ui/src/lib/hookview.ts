// Words and lookups for hooks, without any state: what an endpoint's state is called, the hooks a
// config defines, and what an input says about the address its hook gave it. No imports of runes:
// the unit tests load this file.

import type { HookEndpointStatus } from './api-types';

/** The hook points an endpoint can serve. */
export type HookPoint = 'input_resolve' | 'config_validate' | 'epg_fetch';

type Row = Record<string, unknown>;

/** The ids of the endpoints of one hook point in a config (what a picker lists; also hooks not yet saved). */
export function hookIds(config: unknown, point: HookPoint): { id: string; enabled: boolean; script: boolean }[] {
  const list = ((config as { hooks?: { endpoints?: Row[] } } | null)?.hooks?.endpoints ?? []) as Row[];
  return list
    .filter((e) => e && e.type === point && typeof e.id === 'string' && e.id !== '')
    .map((e) => ({ id: e.id as string, enabled: e.enabled !== false, script: e.exec != null }));
}

/** The state of an endpoint as a word. */
export function stateWord(e: Pick<HookEndpointStatus, 'state' | 'enabled'>): string {
  if (!e.enabled) return 'Disabled';
  switch (e.state) {
    case 'ok':
      return 'Working';
    case 'failing':
      return 'Failing';
    case 'open':
      return 'Paused after errors';
    case 'broken':
      return 'Cannot start';
    default:
      return 'Not used yet';
  }
}

/** The mark that goes with a state word. */
export function stateMark(e: Pick<HookEndpointStatus, 'state' | 'enabled'>): 'onair' | 'degraded' | 'starting' | 'error' | 'off' {
  if (!e.enabled) return 'off';
  switch (e.state) {
    case 'ok':
      return 'onair';
    case 'failing':
      return 'degraded';
    case 'open':
    case 'broken':
      return 'error';
    default:
      return 'starting';
  }
}

/** What an input shows of the hook it is bound to: the state word, and on failure the reason. */
export function resolveWord(state: string): string {
  switch (state) {
    case 'fresh':
      return 'address received';
    case 'cached':
      return 'address from the cache';
    case 'stale':
      return 'using an old address';
    case 'configured':
      return 'using the configured address';
    case 'resolving':
      return 'asking the hook';
    case 'failed':
      return 'failed';
    default:
      return state;
  }
}

export const SCRIPTS_OFF = 'Will not run: scripts are off on this server';

/** The reason an input shows under its address: the hook's own words, without the "hook `id` failed:" lead the log has. */
export function resolveReason(hook: string, error: string): string {
  return error.replace(new RegExp(`^hook [\`']?${hook.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}[\`']? (failed|refused)[:,]? ?`, 'i'), '').trim() || error;
}
