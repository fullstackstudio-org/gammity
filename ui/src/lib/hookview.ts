// Words and lookups for hooks, without any state: what an endpoint's state is called, the hooks a
// config defines, and what an input says about the address its hook gave it. No imports of runes:
// the unit tests load this file.

import { duration } from './format.ts';
import type { BackupExternal, HookEndpointStatus, HookQueue, HookSelectStream, ResolveInfo } from './api-types';

/** The hook points an endpoint can serve (the ones a picker lists). */
export type HookPoint =
  | 'input_resolve'
  | 'config_validate'
  | 'epg_fetch'
  | 'output_resolve'
  | 'session_events'
  | 'input_select'
  | 'scte35_decide'
  | 'play_redirect'
  | 'stream_metadata'
  | 'alert_enrich'
  | 'record_done'
  | 'config_changed';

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

/** The hook an output takes its destination from: the config's own binding (`resolve`, or `push.resolve` for HLS and DASH), else the one the server reports. */
export function outputHookId(item: Row, info: Pick<ResolveInfo, 'hook'> | null | undefined): string {
  const own = (item.resolve as { hook?: unknown } | null | undefined)?.hook;
  const push = (item.push as { resolve?: { hook?: unknown } | null } | null | undefined)?.resolve?.hook;
  const id = typeof own === 'string' && own !== '' ? own : typeof push === 'string' && push !== '' ? push : '';
  return id || info?.hook || '';
}

/** What an output row says about its hook: "Address and key from hook x: failed. reason". Never a resolved value. */
export function outputHookLine(item: Row, info: ResolveInfo | null | undefined): { hook: string; state: string; reason: string; bad: boolean } | null {
  const hook = outputHookId(item, info);
  if (!hook) return null;
  const state = info ? resolveWord(info.state) : '';
  const reason = info?.state === 'failed' && info.error ? resolveReason(hook, info.error) : '';
  return { hook, state, reason, bad: info?.state === 'failed' || info?.state === 'stale' };
}

/** Events a session hook lost, all reasons together. */
export function droppedTotal(q: Pick<HookQueue, 'dropped'>): number {
  const d = q.dropped;
  return d.disk_error + d.expired + d.queue_full + d.refused + d.spool_full;
}

/** The reasons events were lost, as words, for the ones that are not zero. */
export function droppedReasons(q: Pick<HookQueue, 'dropped'>): string[] {
  const d = q.dropped;
  const words: [number, string][] = [
    [d.queue_full, 'queue full'],
    [d.spool_full, 'disk space full'],
    [d.expired, 'too old'],
    [d.refused, 'refused by the receiver'],
    [d.disk_error, 'disk error'],
  ];
  return words.filter(([n]) => n > 0).map(([n, w]) => `${n} ${w}`);
}

// ---- the round 3 hooks ------------------------------------------------------------------------

/** What each hook point does, in the words of the status list. */
export const HOOK_KIND: Record<string, string> = {
  input_resolve: 'Gets the address of an input',
  config_validate: 'Checks a change before it is saved',
  epg_fetch: 'Fetches a programme guide',
  output_resolve: 'Gets the address or key of a push output',
  session_events: 'Receives session events (billing, audience)',
  source_discover: 'Lists the channels of a provisioning source',
  input_select: 'Advises which input of a stream to prefer',
  scte35_decide: 'Decides what happens at an ad break',
  play_redirect: 'Says where the balancer sends a viewer',
  stream_metadata: 'Gives names and logos of streams',
  alert_enrich: 'Adds details to an alert',
  record_done: 'Receives every sealed recording',
  config_changed: 'Receives every config change',
};

/** What uses an endpoint, sorted by the kind of binding the API names (`<stream>/<id>`, `epg:<id>`, `select:<stream>`, ...). */
export interface HookUses {
  inputs: string[];
  outputs: string[];
  sources: string[];
  provisioning: string[];
  select: string[];
  scte35: string[];
  balancer: boolean;
  exporters: string[];
}

export function hookUses(e: Pick<HookEndpointStatus, 'type' | 'bindings'>): HookUses {
  const named = (prefix: string) => e.bindings.filter((b) => b.startsWith(prefix)).map((b) => b.slice(prefix.length));
  const plain = e.bindings.filter((b) => !/^(epg|provisioning|select|scte35|exporter):/.test(b) && b !== 'balancer');
  return {
    inputs: e.type === 'output_resolve' ? [] : plain,
    outputs: e.type === 'output_resolve' ? plain : [],
    sources: named('epg:'),
    provisioning: named('provisioning:'),
    select: named('select:'),
    scte35: named('scte35:'),
    balancer: e.bindings.includes('balancer'),
    exporters: named('exporter:'),
  };
}

/** The line that says an endpoint has nothing bound to it yet; empty when it is used (or needs no binding). */
export function unusedText(e: Pick<HookEndpointStatus, 'type' | 'bindings'>): string {
  const u = hookUses(e);
  const bound = u.inputs.length + u.outputs.length + u.sources.length + u.provisioning.length + u.select.length + u.scte35.length + u.exporters.length + (u.balancer ? 1 : 0);
  if (bound > 0) return '';
  switch (e.type) {
    case 'config_validate':
      return 'Asked before every change is saved';
    case 'session_events':
    case 'record_done':
    case 'config_changed':
      return '';
    case 'input_resolve':
      return 'No input uses it yet';
    case 'output_resolve':
      return 'No output uses it yet';
    case 'source_discover':
    case 'stream_metadata':
      return 'No provisioning source uses it yet';
    case 'input_select':
      return 'No stream asks it yet';
    case 'scte35_decide':
      return 'No stream sends its ad breaks to it yet';
    case 'play_redirect':
      return 'The balancer does not ask it yet';
    case 'alert_enrich':
      return 'No alert exporter asks it yet';
    default:
      return 'No guide source uses it yet';
  }
}

const span = (ms: number): string => duration(Math.max(0, Math.round(ms / 1000)));

/** `4 min left` for a hook answer that lapses at `untilMs`; "running out" when it is due. */
export function leftWord(untilMs: number, now: number): string {
  return untilMs - now < 1000 ? 'running out' : `${span(untilMs - now)} left`;
}

/**
 * What the external layer of the failover says about one input: a preference of an `input_select`
 * hook, an ad break that put it on air, or an input the hook asked to avoid. Null when it says nothing.
 */
export function externalNote(ext: BackupExternal | null | undefined, input: string, now: number): string | null {
  if (!ext) return null;
  const hook = ext.hook ? ` ${ext.hook}` : '';
  if (ext.source === 'scte35') {
    return ext.prefer === input ? `On air for an ad break from hook${hook}, ${leftWord(ext.until_ms, now)}` : null;
  }
  if (ext.prefer === input) return `Preferred by hook${hook}, ${leftWord(ext.until_ms, now)}`;
  if ((ext.avoid ?? []).includes(input)) return `Avoided by hook${hook}, ${leftWord(ext.until_ms, now)}`;
  return null;
}

/** The whole external layer as one sentence for the failover section; empty when no hook has a say. */
export function externalLine(ext: BackupExternal | null | undefined, now: number): string {
  if (!ext) return '';
  const hook = ext.hook ? ` ${ext.hook}` : '';
  if (ext.source === 'scte35') {
    const when = ext.from_ms != null && ext.from_ms > now ? `starts in ${span(ext.from_ms - now)}` : ext.on_air ? 'on air now' : 'not on air yet';
    return `An ad break from hook${hook}${ext.prefer ? ` shows input ${ext.prefer}` : ''}: ${when}, ${leftWord(ext.until_ms, now)}.`;
  }
  const avoid = (ext.avoid ?? []).length > 0 ? `, avoids ${(ext.avoid ?? []).join(', ')}` : '';
  const air = ext.prefer ? (ext.on_air ? ' (on air now)' : ' (not on air: it is not healthy or a choice by hand comes first)') : '';
  return `Hook${hook} ${ext.prefer ? `prefers input ${ext.prefer}${air}` : 'has an opinion'}${avoid}, ${leftWord(ext.until_ms, now)}.`;
}

/** What an `input_select` endpoint did for one stream, in a sentence. */
export function selectWords(s: HookSelectStream, now: number): string {
  const parts: string[] = [];
  if (s.outcome === 'advice' && s.prefer) {
    const until = s.until ? Date.parse(s.until) : NaN;
    parts.push(`prefers ${s.prefer}${(s.avoid ?? []).length > 0 ? `, avoids ${(s.avoid ?? []).join(', ')}` : ''}${Number.isNaN(until) ? '' : `, ${leftWord(until, now)}`}`);
  } else if (s.outcome === 'no_opinion') parts.push('has no opinion');
  else if (s.outcome === 'failed') parts.push('gave no usable answer');
  else parts.push('not asked yet');
  return parts.join('');
}

/** How a hook was asked, in words (`start`, `health`, `switch`, `interval`). */
export function askedWhy(reason: string | null | undefined): string {
  switch (reason) {
    case 'start':
      return 'at start';
    case 'health':
      return 'after an input changed health';
    case 'switch':
      return 'after a switch';
    case 'interval':
      return 'on its timer';
    default:
      return '';
  }
}

/** The label of a balancer reason, including `hook`. */
export const BALANCER_REASON: Record<string, string> = {
  weighted: 'By weight',
  zone: 'By zone',
  dvr_range: 'Holds the archive range',
  unaligned: 'Aligned nodes first',
  overloaded: 'All full',
  draining: 'Only draining nodes',
  no_candidate: 'No node could serve',
  hook: 'Chosen by a hook',
};
