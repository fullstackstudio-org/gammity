// What the Provisioning page says: the proposal of a source in groups (new, changed, gone, cannot
// apply), a calm status line per source, the change that adds a source (the hook endpoint, the
// template and the source in one config write) and the "from <source>" badge of a stream. Pure
// functions (no Svelte, no window), so the unit tests load this file on its own.

import type { ProvisioningCounts, ProvisioningItem, ProvisioningSourceStatus } from './api-types.ts';
import { slugId, uniqueId } from './ids.ts';
import { clearStoredSecrets } from './streamedit.ts';

type Obj = Record<string, unknown>;

const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);

// ---- the proposal in groups ----------------------------------------------------------------

export type GroupKey = 'new' | 'changed' | 'gone' | 'blocked';

export interface ItemGroup {
  key: GroupKey;
  title: string;
  /** One quiet sentence under the title. */
  hint: string;
  items: ProvisioningItem[];
}

const GROUPS: { key: GroupKey; title: string; hint: string }[] = [
  { key: 'new', title: 'New', hint: 'Channels of the list that have no stream yet. Each becomes a copy of the template.' },
  { key: 'changed', title: 'Changed', hint: 'Streams whose channel changed at the provider.' },
  { key: 'gone', title: 'Gone', hint: 'Streams whose channel is no longer in the list.' },
  { key: 'blocked', title: 'Cannot apply', hint: 'These stay as they are until the reason is gone.' },
];

/** Which group an item sits in: an item with a problem cannot be applied whatever it does. */
export function groupOf(item: ProvisioningItem): GroupKey {
  if (item.problems.length > 0) return 'blocked';
  switch (item.action) {
    case 'add':
      return 'new';
    case 'disable':
    case 'remove':
      return 'gone';
    default:
      return 'changed';
  }
}

/** What a `metadata` source says in the group of changed streams (it never adds or removes a stream). */
const METADATA_CHANGED = 'Streams whose name, logo or other details differ from the list of your CMS.';

/** The proposal as the groups that have items, in the order the page shows them (`metadata`: the proposal of a source of names and logos). */
export function groupItems(items: ProvisioningItem[], metadata = false): ItemGroup[] {
  return GROUPS.map((g) => ({ ...g, hint: metadata && g.key === 'changed' ? METADATA_CHANGED : g.hint, items: items.filter((i) => groupOf(i) === g.key) })).filter((g) => g.items.length > 0);
}

/** The keys of the items that can be applied (not the ones with a problem). */
export function applicableKeys(items: ProvisioningItem[]): string[] {
  return items.filter((i) => i.problems.length === 0).map((i) => i.key);
}

const FIELD_WORDS: Record<string, string> = {
  name: 'name',
  category: 'category',
  logo: 'logo',
  tvg_id: 'guide id',
  inputs: 'inputs',
  description: 'description',
  tags: 'tags',
  service_name: 'service name',
  provider: 'provider',
};

/** `inputs[0].url` is the setting `inputs`: the first part of a changed path, in plain words. */
export function fieldWord(path: string): string {
  const head = path.split(/[.[]/)[0];
  return FIELD_WORDS[head] ?? head.replace(/_/g, ' ');
}

/** The changed fields of an update, each once, in plain words. */
export function changedFields(item: ProvisioningItem): string[] {
  const out: string[] = [];
  for (const path of item.changes) {
    if (path === 'enabled' || path.startsWith('provisioned')) continue;
    const word = fieldWord(path);
    if (!out.includes(word)) out.push(word);
  }
  return out;
}

/** What applying the item does, in one short phrase. */
export function itemWords(item: ProvisioningItem): string {
  switch (item.action) {
    case 'add':
      return 'New stream';
    case 'update': {
      const fields = changedFields(item);
      return fields.length > 0 ? `Changes the ${fields.join(', ')}` : 'Changes the stream';
    }
    case 'enable':
      return 'Back in the list: turns the stream on again';
    case 'disable':
      return 'No longer in the list: turns the stream off';
    case 'remove':
      return 'No longer in the list: removes the stream';
    default:
      return item.action;
  }
}

/** "2 new, 1 changed": the items as a short sentence (the label of the Apply button and its review). */
export function summaryWords(items: ProvisioningItem[]): string {
  const n = (key: GroupKey) => items.filter((i) => groupOf(i) === key).length;
  const parts = [
    [n('new'), 'new'],
    [n('changed'), 'changed'],
    [n('gone'), 'gone'],
  ] as const;
  const said = parts.filter(([c]) => c > 0).map(([c, w]) => `${c} ${w}`);
  return said.length > 0 ? said.join(', ') : 'nothing';
}

/** How many items the proposal has that can be applied. */
export function pendingTotal(c: ProvisioningCounts): number {
  return c.add + c.update + c.enable + c.disable + c.remove - c.problems;
}

// ---- the status line ----------------------------------------------------------------------

/** `5 min ago`, `2 h ago`, `3 days ago` (`at` is RFC 3339, `now` is milliseconds). */
export function agoWords(at: string, now: number): string {
  const ms = Date.parse(at);
  if (Number.isNaN(ms)) return '';
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 45) return 'just now';
  return `${span(s)} ago`;
}

/** `in 5 min`, `in 2 h`, `any moment now` when it is due. */
export function untilWords(at: string, now: number): string {
  const ms = Date.parse(at);
  if (Number.isNaN(ms)) return '';
  const s = Math.round((ms - now) / 1000);
  if (s < 45) return 'any moment now';
  return `in ${span(s)}`;
}

function span(s: number): string {
  if (s < 3600) return `${Math.max(1, Math.round(s / 60))} min`;
  if (s < 86400) return `${Math.round(s / 3600)} h`;
  const d = Math.round(s / 86400);
  return d === 1 ? '1 day' : `${d} days`;
}

export type SourceTone = 'ok' | 'wait' | 'bad' | 'off';

export interface SourceLine {
  tone: SourceTone;
  /** The state in one or two words (the pill). */
  state: string;
  /** The line under the title: last run, next run. */
  text: string;
  /** Why the last run failed, or why the proposal waits. */
  problem: string | null;
}

/**
 * The calm line of a source: when it last asked, when it asks next, and what went wrong. Nothing
 * shows an address or an answer; the server leaves those out.
 */
export function sourceLine(s: ProvisioningSourceStatus, schedules: boolean, now: number): SourceLine {
  if (!s.enabled || s.state === 'disabled') {
    return { tone: 'off', state: 'Turned off', text: 'This source is turned off: it asks nothing and proposes nothing.', problem: null };
  }
  const parts: string[] = [];
  const last = s.last_run;
  if (last) {
    const when = agoWords(last.at, now);
    if (last.result === 'failed') parts.push(`Last run failed ${when}.`);
    else if (last.result === 'unchanged') parts.push(`Last run ${when}: the list had not changed.`);
    else parts.push(`Last run ${when}: ${plural(s.channels, s.type === 'metadata' ? 'stream' : 'channel')}.`);
  } else {
    parts.push('Not asked yet.');
  }
  if (s.next_run) parts.push(`Next run ${untilWords(s.next_run, now)}.`);
  else if (!schedules) parts.push('The cluster controller runs the schedule.');
  else parts.push('Runs when you ask.');
  if (s.skipped > 0) parts.push(`${plural(s.skipped, 'channel')} skipped${s.skipped_reason ? `: ${s.skipped_reason}` : ''}.`);
  const text = parts.join(' ');
  if (s.state === 'running') return { tone: 'wait', state: 'Asking', text, problem: null };
  if (s.state === 'failing') return { tone: 'bad', state: 'Failing', text, problem: s.error ?? 'The hook did not answer.' };
  if (s.held) return { tone: 'wait', state: 'Waiting for review', text, problem: s.held };
  if (s.error) return { tone: 'bad', state: 'Cannot use the list', text, problem: s.error };
  if (s.state === 'idle') return { tone: 'wait', state: 'Not asked yet', text, problem: null };
  return { tone: 'ok', state: 'Working', text, problem: null };
}

function plural(n: number, noun: string): string {
  return `${n} ${noun}${n === 1 ? '' : 's'}`;
}

// ---- the badge on a stream --------------------------------------------------------------------

export interface ProvisionedMark {
  source: string;
  key: string;
  missing: boolean;
}

/** The marker of a stream made by a source (`streams[].provisioned`), or null. */
export function provisionedOf(stream: unknown): ProvisionedMark | null {
  const p = isObj(stream) ? stream.provisioned : null;
  if (!isObj(p) || typeof p.source !== 'string' || p.source === '') return null;
  return { source: p.source, key: typeof p.key === 'string' ? p.key : '', missing: p.missing === true };
}

/** The words of the small badge: `from provider-a`. */
export function badgeWords(mark: ProvisionedMark): string {
  return `from ${mark.source}`;
}

/** The hover text of the badge. */
export function badgeTitle(mark: ProvisionedMark): string {
  const gone = mark.missing ? ' Its channel is no longer in the list, so it is turned off.' : '';
  return `Made and kept in step by the provisioning source ${mark.source} (channel ${mark.key}).${gone}`;
}

// ---- adding a source ---------------------------------------------------------------------

export interface NewSource {
  /** The address of the hook that lists the channels. */
  url: string;
  /** Id of an existing disabled stream used as the template; empty when `copyFrom` makes one. */
  template: string;
  /** The stream to make a template from, when `template` is empty. */
  copyFrom?: string;
  /** `review` (default) or `auto`. */
  apply: 'review' | 'auto';
  /** The id of the source; made from the address when empty. */
  id?: string;
  /** Signing secret of the hook (optional). */
  secret?: string;
  /** More options. */
  refreshS?: number;
  onMissing?: 'disable' | 'remove' | 'keep';
  idPrefix?: string;
  params?: Record<string, string>;
}

/** The longest source id: the default `id_prefix` is the id plus `-` and may have 16 characters. */
const MAX_SOURCE_ID = 15;

/** A readable id for a source from the address of its hook (`https://api.provider.example.net/x` -> `example`). */
export function sourceIdFromUrl(url: string, taken: Iterable<string>): string {
  let base = '';
  try {
    const host = new URL(url.trim()).hostname.replace(/^\[|\]$/g, '');
    const labels = host.split('.').filter(Boolean);
    const ip = /^[\d.]+$/.test(host) || host.includes(':');
    base = !ip && labels.length >= 2 ? slugId(labels[labels.length - 2]) : '';
  } catch {
    base = '';
  }
  return uniqueId((base || 'source').slice(0, MAX_SOURCE_ID - 3), taken);
}

/** The ids used by the sources of a config. */
export function sourceIds(config: unknown): string[] {
  const list = isObj(config) && isObj(config.provisioning) ? config.provisioning.sources : null;
  return Array.isArray(list) ? list.filter(isObj).map((s) => String(s.id ?? '')) : [];
}

/** The disabled streams of a config: the ones that can be a template. */
export function templateChoices(config: unknown): { id: string; name: string }[] {
  const list = isObj(config) && Array.isArray(config.streams) ? config.streams : [];
  return list
    .filter((s): s is Obj => isObj(s) && s.enabled === false && typeof s.id === 'string' && !provisionedOf(s))
    .map((s) => ({ id: String(s.id), name: typeof s.name === 'string' && s.name !== '' ? s.name : String(s.id) }));
}

/** The streams a template can be made from: every stream that is not a copy made by a source. */
export function copyChoices(config: unknown): { id: string; name: string }[] {
  const list = isObj(config) && Array.isArray(config.streams) ? config.streams : [];
  return list
    .filter((s): s is Obj => isObj(s) && typeof s.id === 'string' && !provisionedOf(s))
    .map((s) => ({ id: String(s.id), name: typeof s.name === 'string' && s.name !== '' ? s.name : String(s.id) }));
}

/**
 * A template made from an existing stream: its settings (outputs, processing, DVR, access) without
 * the inputs, turned off, with no marker and no stored secrets. The channel's inputs come from the
 * provider.
 */
export function templateFrom(stream: Obj, id: string, name: string): Obj {
  const copy = clearStoredSecrets(structuredClone(stream)) as Obj;
  copy.id = id;
  copy.name = name;
  copy.enabled = false;
  copy.inputs = [];
  delete copy.provisioned;
  delete copy.description;
  return copy;
}

export interface Added {
  config: Obj;
  /** The id of the source made. */
  source: string;
  hook: string;
  /** The id of the template stream (made, or the one chosen). */
  template: string;
}

/**
 * The config with the new source: the `source_discover` endpoint, the template stream when one is
 * made from an existing stream, and the source, all in one change. Does not modify `config`.
 */
export function addSource(config: Obj, add: NewSource): Added {
  const next = structuredClone(config) as Obj;
  const hooks = isObj(next.hooks) ? (next.hooks as Obj) : {};
  const endpoints = Array.isArray(hooks.endpoints) ? [...(hooks.endpoints as Obj[])] : [];
  const provisioning = isObj(next.provisioning) ? (next.provisioning as Obj) : {};
  const sources = Array.isArray(provisioning.sources) ? [...(provisioning.sources as Obj[])] : [];
  const streams = Array.isArray(next.streams) ? [...(next.streams as Obj[])] : [];

  const id = add.id?.trim() || sourceIdFromUrl(add.url, sources.map((s) => String(s.id)));
  const hook = uniqueId(`${id}-channels`.slice(0, 40), endpoints.map((e) => String(e.id)));

  let template = add.template;
  if (template === '' && add.copyFrom) {
    const from = streams.find((s) => s.id === add.copyFrom);
    if (from) {
      template = uniqueId(`${id}-template`, streams.map((s) => String(s.id)));
      streams.push(templateFrom(from, template, `Template of ${id}`));
    }
  }

  const endpoint: Obj = { type: 'source_discover', id: hook, url: add.url.trim() };
  if (add.secret) endpoint.secret = add.secret;
  endpoints.push(endpoint);

  const source: Obj = { type: 'discover', id, hook, template, apply: add.apply };
  if (add.refreshS !== undefined) source.refresh_s = add.refreshS;
  if (add.onMissing && add.onMissing !== 'disable') source.on_missing = add.onMissing;
  if (add.idPrefix) source.id_prefix = add.idPrefix;
  if (add.params && Object.keys(add.params).length > 0) source.params = add.params;
  sources.push(source);

  next.hooks = { ...hooks, endpoints };
  next.provisioning = { ...provisioning, sources };
  next.streams = streams;
  return { config: next, source: id, hook, template };
}

/** The config with the `ignore` list of a source set (an empty list leaves the key out). */
export function setIgnored(config: Obj, sourceId: string, keys: string[]): Obj {
  const next = structuredClone(config) as Obj;
  const provisioning = isObj(next.provisioning) ? (next.provisioning as Obj) : {};
  const sources = Array.isArray(provisioning.sources) ? (provisioning.sources as Obj[]) : [];
  for (const s of sources) {
    if (s.id !== sourceId) continue;
    if (keys.length > 0) s.ignore = keys;
    else delete s.ignore;
  }
  next.provisioning = { ...provisioning, sources };
  return next;
}

/** The config with the keys added to the `ignore` list of a source (never proposed again). */
export function ignoreKeys(config: Obj, sourceId: string, keys: string[]): Obj {
  const sources = (config.provisioning as { sources?: Obj[] } | undefined)?.sources ?? [];
  const have = sources.find((s) => s.id === sourceId)?.ignore;
  return setIgnored(config, sourceId, [...new Set([...(Array.isArray(have) ? (have as string[]) : []), ...keys])]);
}

export interface NewMetadataSource {
  /** The address of the hook that gives names and logos. */
  url: string;
  /** The id of the source; made from the address when empty. */
  id?: string;
  /** Signing secret of the hook (optional). */
  secret?: string;
  /** `auto` (default for this kind: these fields restart nothing) or `review`. */
  apply?: 'review' | 'auto';
  refreshS?: number;
  /** Stream ids or `tag:<tag>`; empty: every stream. */
  streams?: string[];
  params?: Record<string, string>;
}

/**
 * The config with a source of names and logos: the `stream_metadata` endpoint and the `metadata` source in one change.
 * The source covers every stream unless `streams` says otherwise. Does not modify `config`.
 */
export function addMetadataSource(config: Obj, add: NewMetadataSource): { config: Obj; source: string; hook: string } {
  const next = structuredClone(config) as Obj;
  const hooks = isObj(next.hooks) ? (next.hooks as Obj) : {};
  const endpoints = Array.isArray(hooks.endpoints) ? [...(hooks.endpoints as Obj[])] : [];
  const provisioning = isObj(next.provisioning) ? (next.provisioning as Obj) : {};
  const sources = Array.isArray(provisioning.sources) ? [...(provisioning.sources as Obj[])] : [];

  const id = add.id?.trim() || sourceIdFromUrl(add.url, sources.map((s) => String(s.id)));
  const hook = uniqueId(`${id}-names`.slice(0, 40), endpoints.map((e) => String(e.id)));

  const endpoint: Obj = { type: 'stream_metadata', id: hook, url: add.url.trim() };
  if (add.secret) endpoint.secret = add.secret;
  endpoints.push(endpoint);

  const source: Obj = { type: 'metadata', id, hook };
  if (add.apply && add.apply !== 'auto') source.apply = add.apply;
  if (add.refreshS !== undefined) source.refresh_s = add.refreshS;
  if (add.streams && add.streams.length > 0) source.streams = add.streams;
  if (add.params && Object.keys(add.params).length > 0) source.params = add.params;
  sources.push(source);

  next.hooks = { ...hooks, endpoints };
  next.provisioning = { ...provisioning, sources };
  return { config: next, source: id, hook };
}
