// Sharing per component (Nodes plan, task 11): the rows of the Sharing section of a neighbor, the
// choices of a row and what each choice writes into the `sync` of the node entry, plus the same rows
// for the defaults of the cluster and a group. The API says per component what a node takes and
// where that comes from (`components[]`, one table in Rust); this file turns that into words and
// turns a choice back into config. Pure functions of plain objects (no Svelte, no window), so the
// unit tests load this file on its own. Nothing here changes the objects it is given.

import type { ComponentState } from './api-types';
import { emptySelection, matchCount, selectionWords, type Selection } from './nodepage.ts';
import { selectorOf } from './link.ts';

type Obj = Record<string, unknown>;

const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T;
const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);
const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);

/** The order `own` lists the fields of a stream in. */
const PARTS = ['inputs', 'outputs', 'dvr', 'transcode', 'epg'];

/** What a choice of a row means. */
export type ChoiceKey = 'inherit' | 'selection' | 'none' | 'own' | 'shared' | 'profiles';

export interface Choice {
  key: ChoiceKey;
  label: string;
  hint: string;
}

/** How a component is chosen: a list of channels, a field every channel has, the transcoding pair, or on / off. */
export type Kind = 'channels' | 'field' | 'transcoding' | 'toggle';

/** The parts of a component the dashboard needs from the API table. */
export type Component = Pick<ComponentState, 'id' | 'label' | 'sections' | 'field' | 'state' | 'source' | 'overridden' | 'inherited' | 'counts' | 'detail'>;

/** A part of the shared config as `GET /cluster/shared` lists it for a node. */
export interface SharedPart {
  scope: string;
  section: string;
  key: string;
}

/** Who decides what the nodes share, as far as this server knows. */
export interface Controller {
  /** This server is the controller. */
  self: boolean;
  id: string | null;
  /** The dashboard of the controller, when it has an address. */
  href: string | null;
}

export function kindOf(c: Pick<Component, 'id' | 'field' | 'sections'>): Kind {
  if (c.id === 'channels') return 'channels';
  if (c.id === 'transcoding') return 'transcoding';
  if ((c.sections ?? []).length === 0 && c.field) return 'field';
  return 'toggle';
}

// ---- the sync of a node entry --------------------------------------------------------------------------------------

/** The `sync` a node entry has (a clone), `{}` without one. */
export function syncOf(entry: Obj): Obj {
  return isObj(entry.sync) ? clone(entry.sync) : {};
}

/** The entry with `sync` set to `sync`; an empty one is left out. */
function withSync(entry: Obj, sync: Obj): Obj {
  const out = clone(entry);
  for (const k of Object.keys(sync)) if (sync[k] === undefined || (Array.isArray(sync[k]) && (sync[k] as unknown[]).length === 0 && k === 'local')) delete sync[k];
  if (Object.keys(sync).length > 0) out.sync = sync;
  else delete out.sync;
  return out;
}

/** The `Selection` a node's `streams` names (empty for `none` and for nothing). */
export function selectionOf(entry: Obj): Selection {
  const s = syncOf(entry).streams;
  const o = isObj(s) ? s : {};
  return { ids: strings(o.ids), categories: strings(o.categories), tags: strings(o.tags) };
}

/** The sections a part of the shared config belongs to, whole: `settings.failover` is `settings`. */
const sectionOfKey = (key: string): string => key.split(/[.:]/)[0];

/** The `local` selectors that keep component `c` local: the keys of its shared parts, a section for a part chosen by entries. */
export function localKeys(c: Pick<Component, 'sections'>, parts: SharedPart[] | null): string[] {
  const sections = c.sections ?? [];
  if (parts === null) return sections.filter((s) => s !== 'settings' && s !== 'link');
  const out: string[] = [];
  for (const p of parts) {
    if (!sections.includes(p.section)) continue;
    const key = p.key.includes(':') ? p.section : p.key;
    if (!out.includes(key)) out.push(key);
  }
  return out;
}

const dropLocal = (local: string[], c: Pick<Component, 'sections'>): string[] => local.filter((x) => !(c.sections ?? []).includes(sectionOfKey(x)));

/** The fields every node keeps for itself, as the cluster and groups say (what `own` absent means). */
export function inheritedOwn(components: Component[]): string[] {
  return PARTS.filter((p) => components.some((c) => c.field === p && c.inherited.state === 'own'));
}

/** The fields this node keeps for itself, as its entry says. */
export function ownNow(entry: Obj, components: Component[]): string[] {
  const own = syncOf(entry).own;
  return Array.isArray(own) ? strings(own) : inheritedOwn(components);
}

/** What the entry says about component `c`, as a choice. */
export function choiceOf(entry: Obj, c: Component, components: Component[]): ChoiceKey {
  const sync = syncOf(entry);
  const local = strings(sync.local);
  switch (kindOf(c)) {
    case 'channels':
      return sync.streams === 'none' ? 'none' : isObj(sync.streams) ? 'selection' : 'inherit';
    case 'transcoding': {
      if (local.some((x) => (c.sections ?? []).includes(sectionOfKey(x)))) return 'none';
      return sync.transcoders === 'none' ? 'profiles' : 'inherit';
    }
    case 'field': {
      if (!Array.isArray(sync.own) || !c.field) return 'inherit';
      if (strings(sync.own).includes(c.field)) return 'own';
      return inheritedOwn(components).includes(c.field) ? 'shared' : 'inherit';
    }
    default:
      return local.some((x) => (c.sections ?? []).includes(sectionOfKey(x))) ? 'none' : 'inherit';
  }
}

/** The entry with component `c` chosen as `choice`. `inherit` is Reset: what the node wrote for `c` is taken out. */
export function withChoice(entry: Obj, c: Component, choice: ChoiceKey, components: Component[], parts: SharedPart[] | null, selection?: Selection): Obj {
  const sync = syncOf(entry);
  const kind = kindOf(c);
  if (kind === 'channels') {
    delete sync.multiplexes;
    if (choice === 'inherit') delete sync.streams;
    else if (choice === 'none') {
      sync.streams = 'none';
      sync.multiplexes = 'none';
    } else sync.streams = selectorOf(selection?.ids ?? [], selection?.categories ?? [], selection?.tags ?? []) ?? {};
  } else if (kind === 'transcoding') {
    let local = dropLocal(strings(sync.local), c);
    delete sync.transcoders;
    if (choice === 'profiles') sync.transcoders = 'none';
    else if (choice === 'none') {
      sync.transcoders = 'none';
      local = [...local, ...localKeys({ sections: ['transcode_profiles'] }, parts)];
    }
    sync.local = local;
  } else if (kind === 'field') {
    if (c.field) {
      const base = inheritedOwn(components);
      const current = new Set(Array.isArray(sync.own) ? strings(sync.own) : base);
      // Reset follows the cluster for this field and leaves the other fields as they are.
      if (choice === 'own' || (choice === 'inherit' && base.includes(c.field))) current.add(c.field);
      else current.delete(c.field);
      const next = PARTS.filter((p) => current.has(p));
      if (next.join() === base.join()) delete sync.own;
      else sync.own = next;
    }
  } else {
    const local = dropLocal(strings(sync.local), c);
    sync.local = choice === 'none' ? [...local, ...localKeys(c, parts)] : local;
  }
  return withSync(entry, sync);
}

/** Whether the node has anything written about `c` (a Reset would change something). */
export const overridden = (entry: Obj, c: Component, components: Component[]): boolean => choiceOf(entry, c, components) !== 'inherit';

// ---- the words ---------------------------------------------------------------------------------------------------------

const cap = (s: string) => (s === '' ? s : s[0].toUpperCase() + s.slice(1));

/** The choices of a row. `inheritsOwn`: the cluster says every node keeps its own (a node can take the shared one). */
export function choicesOf(c: Component, components: Component[]): Choice[] {
  const same: Choice = { key: 'inherit', label: 'Same as the cluster', hint: 'Follows what the cluster shares.' };
  switch (kindOf(c)) {
    case 'channels':
      return [
        same,
        { key: 'selection', label: 'A selection', hint: 'Only the channels with these ids, categories or tags. The others are removed from this node.' },
        { key: 'none', label: 'None', hint: 'No shared channels run on this node.' },
      ];
    case 'transcoding':
      return [
        same,
        { key: 'profiles', label: 'Profiles only', hint: 'The profiles are shared, the transcoders are this node’s own.' },
        { key: 'none', label: 'None', hint: 'Neither profiles nor transcoders are shared with this node.' },
      ];
    case 'field': {
      const base = inheritedOwn(components).includes(c.field ?? '');
      return [
        base ? { key: 'inherit', label: 'Its own, like the cluster', hint: 'Each node keeps its own.' } : same,
        base ? { key: 'shared', label: 'Shared', hint: 'This node takes the shared one.' } : { key: 'own', label: 'Its own', hint: 'This node keeps its own on every shared channel.' },
      ];
    }
    default:
      return [same, { key: 'none', label: 'Not shared', hint: 'This node keeps its own and takes nothing of this from the cluster.' }];
  }
}

/** Where a component comes from, in words. */
export function fromWords(c: Pick<Component, 'source'>, overriddenNow: boolean): string {
  if (overriddenNow || c.source.kind === 'node') return 'Set on this node';
  if (c.source.kind === 'group') return `From group ${c.source.id ?? ''}`.trim();
  if (c.source.kind === 'cluster') return 'From the cluster';
  return 'Nobody shares it';
}

/** What a component is without the node's own `sync`, in a phrase ("Shared in full by the cluster"). */
export function inheritedWords(c: Pick<Component, 'inherited'>): string {
  const from = c.inherited.source.kind === 'group' ? ` by group ${c.inherited.source.id ?? ''}`.trimEnd() : c.inherited.source.kind === 'cluster' ? ' by the cluster' : '';
  switch (c.inherited.state) {
    case 'local':
      return c.inherited.source.kind === 'none' ? 'Not shared by the cluster' : 'Kept on each node';
    case 'own':
      return `Each node keeps its own${from ? `, says ${from.replace(/^ by /, '')}` : ''}`;
    case 'selection':
      return `Partly shared${from}`;
    default:
      return `Shared in full${from}`;
  }
}

/** What the API says a node does with a component, as a short phrase ("42 of 182 channels"). */
export function valueWords(c: Pick<Component, 'state' | 'detail'>): string {
  switch (c.state) {
    case 'local':
      return c.detail === 'not shared' ? 'Not shared by the cluster' : 'Kept on this node';
    case 'own':
      return 'This node keeps its own';
    case 'selection':
      return c.detail === 'part of it is shared' ? 'Part of it' : cap(c.detail);
    default:
      return c.detail === 'shared' ? 'Shared in full' : cap(c.detail);
  }
}

/** The count of the channels of a component: what it takes and what the shared document holds; null when unknown. */
export function channelCounts(c: Pick<Component, 'counts'>): { taken: number; total: number } | null {
  const n = (c.counts ?? []).find((x) => x.section === 'streams');
  return n ? { taken: n.taken, total: n.total } : null;
}

export interface Channel {
  id: string;
  category?: string | null;
  tags?: string[] | null;
}

/** "42 of 182 channels" for a selection among `channels` (this server's shared channels), or "N channels" when the total is not known. */
export function selectionCount(selection: Selection, channels: Channel[]): { matches: number; total: number } {
  return { matches: matchCount(selection, channels), total: channels.length };
}

export interface Row {
  id: string;
  label: string;
  kind: Kind;
  /** Nobody shares the component: nothing to choose. */
  shared: boolean;
  /** What the node does with it (the saved state, or what the draft would make of it). */
  value: string;
  /** Where that comes from. */
  from: string;
  /** What the component would be without anything the node wrote ("Shared in full by the cluster"). */
  inherited: string;
  /** The node wrote something for it (the draft, not the saved entry). */
  overridden: boolean;
  /** The draft differs from the saved entry here. */
  changed: boolean;
  choice: ChoiceKey;
  choices: Choice[];
}

/** The state of a row after a choice that is not saved yet, in words. */
function pending(c: Component, choice: ChoiceKey, entry: Obj, channels: Channel[] | null): string {
  switch (kindOf(c)) {
    case 'channels': {
      if (choice === 'none') return 'None of the channels';
      if (choice === 'inherit') return 'All the shared channels';
      const sel = selectionOf(entry);
      if (emptySelection(sel)) return 'Nothing selected yet';
      if (!channels) return `Channels matching ${selectionWords(sel)}`;
      const n = selectionCount(sel, channels);
      return `${n.matches} of ${n.total} channels`;
    }
    case 'transcoding':
      return choice === 'none' ? 'Not shared with this node' : choice === 'profiles' ? 'The profiles only' : 'Shared in full';
    case 'field':
      return choice === 'own' ? 'This node keeps its own' : 'Shared in full';
    default:
      return choice === 'none' ? 'Not shared with this node' : 'Shared in full';
  }
}

/** What an entry says about one component, as text: two entries with the same slice treat it the same. */
const slice = (e: Obj, c: Component, components: Component[]): string => {
  const choice = choiceOf(e, c, components);
  return JSON.stringify([choice, choice === 'selection' ? selectionOf(e) : null]);
};

/** The rows of the Sharing section: `components` from the API, the entry as it is being edited, the entry as saved. */
export function rowsOf(components: Component[], entry: Obj, stored: Obj, channels: Channel[] | null): Row[] {
  return components.map((c) => {
    const choice = choiceOf(entry, c, components);
    const changed = slice(entry, c, components) !== slice(stored, c, components);
    const shared = c.inherited.source.kind !== 'none';
    return {
      id: c.id,
      label: c.label,
      kind: kindOf(c),
      shared,
      value: changed ? pending(c, choice, entry, channels) : valueWords(c),
      from: fromWords(c, choice !== 'inherit'),
      inherited: inheritedWords(c),
      overridden: choice !== 'inherit',
      changed,
      choice,
      choices: choicesOf(c, components),
    };
  });
}

/** What blocks a save: a selection that names nothing. */
export function sharingProblem(entry: Obj): string | null {
  const sync = syncOf(entry);
  if (isObj(sync.streams) && emptySelection(selectionOf(entry))) return 'Name at least one channel, category or tag, or choose another option for the channels.';
  return null;
}

// ---- what a change takes away -------------------------------------------------------------------------------------

/**
 * The sentences the review starts with: what stops running on the node, and what changes about how it follows the
 * cluster. "12 channels leave gpu-2". Empty when nothing the node takes changes.
 */
export function leaving(node: string, components: Component[], saved: Obj, draft: Obj, channels: Channel[] | null): string[] {
  const notes: string[] = [];
  for (const c of components) {
    const now = choiceOf(draft, c, components);
    if (slice(saved, c, components) === slice(draft, c, components)) continue;
    if (kindOf(c) === 'channels') {
      const counts = channelCounts(c);
      const before = counts?.taken ?? null;
      const total = counts?.total ?? channels?.length ?? null;
      let after: number | null = null;
      if (now === 'none') after = 0;
      else if (now === 'inherit') after = total;
      else if (channels) after = Math.min(matchCount(selectionOf(draft), channels), total ?? Infinity);
      if (before !== null && after !== null) {
        if (before > after) notes.push(`${before - after} ${before - after === 1 ? 'channel leaves' : 'channels leave'} ${node}. They stop running there; a channel changed on ${node} itself stays.`);
        else if (after > before) notes.push(`${after - before} ${after - before === 1 ? 'channel comes' : 'channels come'} to ${node}.`);
        else notes.push(`The channels ${node} takes change; their number stays ${after}.`);
      } else if (now === 'none') notes.push(`All shared channels leave ${node}.`);
      else if (now === 'selection') notes.push(`Only the selected channels stay on ${node}; the others leave it.`);
      else notes.push(`The shared channels come to ${node} again.`);
      continue;
    }
    const low = c.label.toLowerCase();
    if (now === 'none') notes.push(`${c.label} is no longer shared with ${node}; it keeps what it has.`);
    else if (now === 'profiles') notes.push(`${node} takes the transcoding profiles but not the transcoders.`);
    else if (now === 'own') notes.push(`${node} keeps its own ${low} on every shared channel.`);
    else if (now === 'shared') notes.push(`${node} takes the shared ${low}.`);
    else notes.push(`${node} follows the cluster again for ${low}.`);
  }
  return notes;
}

// ---- the defaults of the cluster and of a group ----------------------------------------------------------------

/** What `"defaults"` stands for in a share list (crates/gammity-config/src/shared.rs). */
export const DEFAULT_SECTIONS = ['auth', 'users', 'api_tokens', 'epg', 'monitoring', 'streams', 'multiplexes', 'transcoders', 'transcode_profiles', 'softcam', 'cas'];

/** The sections that cannot be named whole (only in parts). */
const PARTS_ONLY = ['settings', 'link'];

/** Whether a share list shares a section whole (`users`), also through `defaults`, unless it is switched off (`users:none`). */
export function sharesWhole(list: string[], section: string): boolean {
  if (list.includes(`${section}:none`)) return false;
  return list.includes(section) || (list.includes('defaults') && DEFAULT_SECTIONS.includes(section));
}

/** Whether a share list names a part of a section (`epg.sources`, `streams:tag=hd`). */
export function sharesPart(list: string[], section: string): boolean {
  return list.some((s) => s.startsWith(`${section}.`) || (s.startsWith(`${section}:`) && !s.endsWith(':none')));
}

export type ScopeChoice = 'shared' | 'sources' | 'profiles' | 'own' | 'local' | 'part';

/** Whether a scope can choose for component `c` here: it is a field, or has a section that can be named whole (`settings` and `link` only in parts). */
export function scopeEditable(c: Pick<Component, 'id' | 'sections' | 'field'>): boolean {
  return kindOf(c) === 'field' || (c.sections ?? []).some((s) => !PARTS_ONLY.includes(s));
}

/** The choices of a component for a scope (the cluster or a group). */
export function scopeChoices(c: Pick<Component, 'id' | 'sections' | 'field'>): { key: ScopeChoice; label: string; hint: string }[] {
  const off = { key: 'local' as const, label: 'Not shared', hint: 'Each node keeps its own.' };
  switch (kindOf(c)) {
    case 'channels':
      return [{ key: 'shared', label: 'Shared', hint: 'Every node takes the channels. A node can take fewer on its page.' }, off];
    case 'field':
      return [
        { key: 'shared', label: 'Same everywhere', hint: 'The shared channels bring this with them.' },
        { key: 'own', label: 'Each node its own', hint: 'A node keeps its own on every shared channel.' },
      ];
    case 'transcoding':
      return [
        { key: 'shared', label: 'Shared', hint: 'Profiles and transcoders.' },
        { key: 'profiles', label: 'Profiles only', hint: 'The profiles are shared, each node has its own transcoders.' },
        off,
      ];
    default:
      if (c.id === 'guide') {
        return [
          { key: 'shared', label: 'Shared', hint: 'Guide sources and their settings.' },
          { key: 'sources', label: 'Sources only', hint: 'Only the guide sources: set up once, used everywhere.' },
          off,
        ];
      }
      return [{ key: 'shared', label: 'Shared', hint: 'Every node takes it.' }, off];
  }
}

/** The share entries of a component for a choice. */
function entriesOf(c: Pick<Component, 'id' | 'sections' | 'field'>, choice: ScopeChoice): string[] {
  const sections = (c.sections ?? []).filter((s) => !PARTS_ONLY.includes(s));
  if (choice === 'local') return [];
  if (c.id === 'guide' && choice === 'sources') return ['epg.sources'];
  if (c.id === 'transcoding' && choice === 'profiles') return ['transcode_profiles'];
  return sections;
}

/** The choice a scope makes for a component: `share` is its list, `own` the fields it keeps. */
export function scopeChoiceOf(c: Pick<Component, 'id' | 'sections' | 'field'>, share: string[], own: string[]): ScopeChoice {
  const kind = kindOf(c);
  if (kind === 'field') return c.field && own.includes(c.field) ? 'own' : 'shared';
  const sections = (c.sections ?? []).filter((s) => !PARTS_ONLY.includes(s));
  if (c.id === 'guide' && !sharesWhole(share, 'epg') && share.includes('epg.sources')) return 'sources';
  if (c.id === 'transcoding' && !sharesWhole(share, 'transcoders') && sharesWhole(share, 'transcode_profiles')) return 'profiles';
  if (sections.length === 0) return 'local';
  if (sections.every((s) => sharesWhole(share, s))) return 'shared';
  if (sections.some((s) => sharesWhole(share, s) || sharesPart(share, s))) return 'part';
  return 'local';
}

/** The share list after choosing `choice` for `c`: its entries are taken out and the entries of the choice are put in; `defaults` stays and is overruled with `:none`. */
export function withScopeChoice(c: Pick<Component, 'id' | 'sections' | 'field'>, share: string[], own: string[], choice: ScopeChoice): { share: string[]; own: string[] } {
  if (kindOf(c) === 'field') {
    const next = own.filter((p) => p !== c.field);
    if (choice === 'own' && c.field) next.push(c.field);
    return { share, own: PARTS.filter((p) => next.includes(p)) };
  }
  const sections = (c.sections ?? []).filter((s) => !PARTS_ONLY.includes(s));
  const mine = (s: string) => sections.includes(sectionOfKey(s));
  let list = share.filter((s) => !mine(s));
  const add = entriesOf(c, choice);
  list = [...list, ...add];
  if (list.includes('defaults')) {
    // A section "defaults" stands for and the choice leaves out is switched off explicitly.
    for (const s of sections) if (DEFAULT_SECTIONS.includes(s) && !add.some((a) => sectionOfKey(a) === s)) list.push(`${s}:none`);
  }
  return { share: list, own };
}
