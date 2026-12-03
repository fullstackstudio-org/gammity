// The editing state of one config entity (a stream, a multiplex or an adapter) on its page. The
// settings are edited in place in the tabs of the page that shows the live state; this class
// holds what those tabs share: the draft, what it is measured against, the problems, the save
// with its review, the conflict flow and the rename.
//
// Saving sends the revision the form was loaded at (If-Match): when the config moved on meanwhile
// the server answers 409 and the page offers to re-apply the edits on the latest version and review
// them again; nothing is ever overwritten blind. Problems from the server (422) appear at their fields.

import { api, ApiFailure, errorText } from './api';
import type { ConfigView } from './api-types';
import { FormContext } from './form/context.svelte';
import { PRIMARY } from './form/layout';
import { pinDefaults, prefillDefaults } from './defaults';
import { IdFollower, numberedId, slugId, uniqueId } from './ids';
import { shortRevision } from './format';
import { followersOf, serverList } from './linkrenames';
import { live } from './live.svelte';
import { describePath } from './pathlabel';
import { loadSchema, prune, validate, type Issue, type Node, type SchemaModel } from './schema';
import { clearStoredSecrets, clone, mergeStream, stableJson } from './streamedit';
import { toasts } from './toast.svelte';
import { fetchPlan, type Plan } from './plan';
import { impactConfirm, impactWords, reviewChangesOn, savedToast, type QuickConfirm } from './directsave';
import { tick } from 'svelte';

type Obj = Record<string, unknown>;

/** What differs between the kinds of entity; everything else is shared. */
export interface EditKind {
  /** `stream`, `multiplex`, `adapter`: used in messages. */
  noun: string;
  /** The definition of the entity in the config schema. */
  def: string;
  /** REST collection path, `/streams`. */
  base: string;
  codes: { notFound: string; exists: string };
  /** Drops the `streams[n].` prefix server paths carry. */
  relative: (path: string) => string;
  /** The tab that shows the setting at a config path. */
  tabOf: (path: string, draft: Obj) => string;
  /** The page of the entity (a hash). */
  hrefOf: (id: string) => string;
  /** The stored settings of an existing entity. */
  read: (id: string) => Promise<{ data: Obj; revision: string }>;
  /** The settings a new entity starts with, optionally a copy of `from`. */
  starter: (from: string | null) => Promise<{ data: Obj; revision: string }>;
  /** Last touch of what is sent (drops settings that do not apply to the chosen kind). */
  finalize?: (out: Obj, draft: Obj) => Obj;
  /** Problems the schema cannot express; checked before saving. */
  extraIssues?: (mine: Obj, id: string | null) => Issue[];
  /** Problems that show while editing, before the first save attempt. */
  earlyIssues?: (mine: Obj, id: string | null) => Issue[];
  /** The id can be changed on an existing entity (a rename that updates what refers to it). */
  rename?: boolean;
  /** The ids a new id must differ from (every entity that shares the id namespace). */
  takenIds?: () => string[];
  /** What the id of a new entity starts with before it is numbered: `stream`, `multiplex`, `dvbt2`. */
  idBase?: (draft: Obj) => string;
  /**
   * The id a new entity has while nothing was typed into its id or name, from its settings now
   * (an adapter: `dvbc-346`). It follows the settings until the id is edited; made unique.
   */
  autoId?: (draft: Obj) => string;
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);

/** Lists of entries that all have an id are compared entry by entry, so a removal is one change. */
function byId(list: unknown[]): Map<string, unknown> | null {
  const out = new Map<string, unknown>();
  for (const item of list) {
    if (!isObj(item) || typeof item.id !== 'string' || out.has(item.id)) return null;
    out.set(item.id, item);
  }
  return out;
}

/** The settings that differ between two versions of an entity, as paths. */
export function changedPaths(before: unknown, after: unknown, path = ''): string[] {
  if (same(before, after)) return [];
  if (isObj(before) && isObj(after)) {
    const out: string[] = [];
    for (const key of new Set([...Object.keys(before), ...Object.keys(after)])) {
      out.push(...changedPaths(before[key], after[key], path === '' ? key : `${path}.${key}`));
    }
    return out;
  }
  if (Array.isArray(before) && Array.isArray(after)) {
    const a = byId(before);
    const b = byId(after);
    const out: string[] = [];
    if (a && b) {
      for (const id of new Set([...a.keys(), ...b.keys()])) out.push(...changedPaths(a.get(id), b.get(id), `${path}[${id}]`));
      // The order of the entries is a setting too.
      if (out.length === 0) out.push(path);
      return out;
    }
    const n = Math.max(before.length, after.length);
    for (let i = 0; i < n; i += 1) out.push(...changedPaths(before[i], after[i], `${path}[${i}]`));
    return out.length > 0 ? out : [path];
  }
  return [path];
}

export class EditSession {
  model = $state.raw<SchemaModel | null>(null);
  ctx = $state.raw<FormContext | null>(null);
  node = $state.raw<Node | null>(null);
  failure = $state<string | null>(null);
  missing = $state(false);
  loaded = $state(false);

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  draft = $state<any>({});
  /** The pruned entity as it was loaded: what "changed" is measured against and merged from. */
  baseObj = $state.raw<Obj>({});
  /**
   * A new entity only: what the form filled in by itself after loading (a tuner picked, the id
   * that follows it), set by `settle()`. Unsaved edits are counted from here, so an untouched
   * form is not dirty; the review of the create still shows everything against `baseObj`.
   */
  private clean = $state.raw<Obj | null>(null);
  /** The entity as the server sent it, for Discard. */
  private raw: Obj = {};
  revision = $state('');
  seqAtLoad = $state(0);

  attempted = $state(false);
  saving = $state(false);
  reviewing = $state(false);
  /**
   * Review is off (`ui.review_changes`) but the change is destructive or has a wide impact: a
   * short plain confirmation instead of the diff.
   */
  confirming = $state<QuickConfirm | null>(null);
  /** The last change saved without review, for its Details (the diff of what was written). */
  lastChange = $state<{ before: string; after: string } | null>(null);
  showLast = $state(false);
  serverIssues = $state.raw<Issue[]>([]);
  general = $state<string | null>(null);
  conflict = $state<{ revision: string | null } | null>(null);
  /** Keeps the id of a new entity in step with its name until the id is typed by hand. */
  private follower: IdFollower | null = null;
  /** A reason the draft cannot be saved right now (the raw JSON on screen does not parse). */
  blocked = $state<string | null>(null);
  /** The page shows this tab: set by the page so a problem opens the tab that holds it. */
  goTab: (tab: string) => void = () => undefined;
  // Parameter properties are set before the fields below are initialised.
  constructor(
    readonly kind: EditKind,
    readonly mode: 'new' | 'edit',
    readonly id: string | null = null,
    readonly from: string | null = null,
  ) {}

  /** The entity is derived by the gammity link (a mirror rule): shown read-only, never saved. */
  derived = $state(false);

  readonly editable = $derived(live.canEditConfig && !this.derived);

  /** The properties of the entity in the schema. */
  readonly props = $derived<Record<string, Node>>(
    this.model && this.node ? (this.model.resolve(this.node).node.properties ?? {}) : {},
  );

  /** The draft as it would be saved. */
  readonly mine = $derived.by((): Obj => {
    if (!this.model || !this.node) return {};
    const out = ((prune(this.model, this.node, this.draft) as Obj | undefined) ?? {}) as Obj;
    return this.kind.finalize ? this.kind.finalize(out, this.draft) : out;
  });

  /** The settings that differ from what is stored. */
  readonly changes = $derived(changedPaths(this.baseObj, this.mine));
  /** The edits of the person: `changes`, but for a new entity counted from what the form filled in. */
  readonly edits = $derived(this.clean ? changedPaths(this.clean, this.mine) : this.changes);
  readonly dirty = $derived(this.edits.length > 0);

  /** The tabs that hold unsaved changes. */
  readonly dirtyTabs = $derived(new Set(this.changes.map((p) => this.kind.tabOf(p, this.draft))));

  // The three below call methods: the parameter properties of the constructor are set after the
  // field initialisers have run, and only the methods read them (when the value is first used).

  /** The id was changed on an existing entity: a rename. */
  readonly renamed = $derived(this.isRenamed());
  readonly clientIssues = $derived<Issue[]>(this.computeClientIssues());
  readonly shown = $derived<Issue[]>(this.attempted ? [...this.clientIssues, ...this.serverIssues] : this.serverIssues);
  /** Problems shown at the fields while editing. */
  readonly liveIssues = $derived<Issue[]>(this.attempted ? this.shown : this.computeEarlyIssues());

  private isRenamed(): boolean {
    return this.mode === 'edit' && !!this.id && typeof this.mine.id === 'string' && this.mine.id !== this.id;
  }

  private computeClientIssues(): Issue[] {
    const taken = this.renamed && (this.kind.takenIds?.() ?? []).includes(this.mine.id as string);
    return [
      ...(this.model && this.node ? validate(this.model, this.node, this.mine) : []),
      ...(this.kind.rename && taken ? [{ path: 'id', message: this.kind.noun === 'adapter' ? 'An adapter with this id already exists. Pick another id.' : 'A stream or multiplex with this id already exists. Pick another id.' }] : []),
      ...(this.kind.extraIssues?.(this.mine, this.id) ?? []),
    ];
  }

  private computeEarlyIssues(): Issue[] {
    return [...(this.kind.earlyIssues?.(this.mine, this.id) ?? []), ...this.serverIssues];
  }

  /** How many problems each tab holds. */
  problemsIn(tab: string): number {
    return this.liveIssues.filter((i) => this.kind.tabOf(i.path, this.draft) === tab).length;
  }

  readonly changedElsewhere = $derived(
    live.configChange.seq > this.seqAtLoad &&
      live.configChange.revision !== this.revision &&
      ['file', 'api'].includes(live.configChange.source),
  );

  /** Run in an effect of the page: keeps the form context in step with the session. */
  syncCtx() {
    if (!this.ctx) return;
    this.ctx.issues = this.liveIssues;
    this.ctx.readonly = !this.editable || this.saving;
    this.ctx.plain = !this.editable;
    this.followName();
  }

  /**
   * A new entity: takes what the form filled in by itself so far (and the id that follows it) as
   * its starting point, so leaving the form untouched asks nothing. Call it once the page made its
   * own choices, before the person touches anything.
   */
  settle() {
    if (this.mode !== 'new' || !this.loaded) return;
    this.followName();
    this.clean = clone(this.mine);
  }

  /** A new entity: its id follows the slug of its name until the person edits the id. */
  private followName() {
    if (this.mode !== 'new' || !this.follower || !this.loaded) return;
    const taken = (this.kind.takenIds?.() ?? []).filter((id) => id !== this.draft.id);
    const auto = this.kind.autoId?.(this.draft);
    const fallback = auto !== undefined ? uniqueId(slugId(auto) || this.kind.noun, taken) : undefined;
    const id = this.follower.next(this.draft.id, this.draft.name, taken, fallback);
    if (id !== null) this.draft.id = id;
  }

  /** The path of the plan request for the review dialog. */
  get planPath(): string | undefined {
    if (this.mode === 'new') {
      const id = typeof this.mine.id === 'string' ? this.mine.id : '';
      return id !== '' ? `${this.kind.base}/${encodeURIComponent(id)}/plan?action=create` : undefined;
    }
    const base = `${this.kind.base}/${encodeURIComponent(this.id ?? '')}/plan`;
    return this.renamed ? `${base}?action=rename` : base;
  }
  /** EPG sources added in this edit that the stream points at: saved in the same change. */
  readonly newSources = $derived<Obj[]>(
    (this.ctx?.pendingSources ?? []).filter((src) => (this.mine.epg as Obj | undefined)?.source === src.id) as Obj[],
  );
  /** The body of the write: the stream, or the rename with it, plus the sources it brings. */
  private body(): Obj {
    const base = this.renamed ? { id: this.mine.id, [this.kind.noun]: this.mine } : this.mine;
    return this.newSources.length > 0 ? { ...base, new_epg_sources: this.newSources } : base;
  }
  planBody = (): unknown => this.body();

  /** Names a setting of a server problem and takes the person to it: its tab opens and it gets the focus. */
  describe = (path: string): { label: string; go?: () => void } => {
    const label = describePath(path, live.configRaw);
    const relative = this.kind.relative(path);
    // A setting outside this entity (an EPG source, another stream) is named but not reachable here.
    if (relative === path) return { label };
    return {
      label,
      go: () => {
        this.goTab(this.kind.tabOf(relative, this.draft));
        void tick().then(() => window.setTimeout(() => this.ctx?.focus(relative), 60));
      },
    };
  };
  get before(): string {
    return stableJson(this.baseObj, 2);
  }
  get after(): string {
    return stableJson(this.mine, 2);
  }

  private async freshRevision(): Promise<string> {
    return (await api.read<ConfigView>('/config')).revision;
  }

  /** Reads the schema and the entity. `silent` keeps the form on screen (a reload after saving). */
  async load(silent = false) {
    if (!silent) {
      this.failure = null;
      this.missing = false;
    }
    try {
      const m = await loadSchema();
      const node = m.def(this.kind.def);
      if (!node) throw new Error(`The config schema has no ${this.kind.noun} definition.`);
      this.model = m;
      this.node = node;
      if (!this.ctx) {
        this.ctx = new FormContext(m);
        this.ctx.canAddSource = this.kind.noun === 'stream';
        this.ctx.selfId = () => (this.kind.noun === 'stream' && typeof this.draft?.id === 'string' && this.draft.id !== '' ? this.draft.id : undefined);
      }

      const reply =
        this.mode === 'edit' && this.id ? await this.kind.read(this.id) : await this.kind.starter(this.from);
      this.derived = !!(reply.data as Obj | null)?.origin;
      // A new entity (not a copy) starts with the defaults of its settings, so it is pinned (task 18.7).
      if (this.mode === 'new' && !this.from) prefillDefaults(m, node, this.kind.def, PRIMARY, reply.data);
      this.raw = clone(reply.data);
      this.draft = clone(reply.data);
      this.follower = null;
      this.clean = null;
      if (this.mode === 'new' && !this.from && (this.draft.id === undefined || this.draft.id === '')) {
        // A new entity starts with an id of its own, which follows its name until it is edited.
        const taken = this.kind.takenIds?.() ?? [];
        const auto = this.kind.autoId?.(this.draft);
        const first =
          auto !== undefined ? uniqueId(slugId(auto) || this.kind.noun, taken) : numberedId(this.kind.idBase?.(this.draft) ?? this.kind.noun, taken);
        this.draft.id = first;
        reply.data.id = first;
        this.raw.id = first;
        this.follower = new IdFollower(first);
      } else if (this.mode === 'new' && typeof this.draft.id === 'string' && this.draft.id !== '') {
        // A copy, or a start from elsewhere (a scanned service): the id it brings must be free too.
        // A start from elsewhere keeps following its name until the id is edited.
        const free = uniqueId(this.draft.id, this.kind.takenIds?.() ?? []);
        if (free !== this.draft.id) {
          this.draft.id = free;
          reply.data.id = free;
          this.raw.id = free;
        }
        if (!this.from) this.follower = new IdFollower(String(this.draft.id));
      }
      this.revision = reply.revision;
      this.baseObj = (prune(m, node, clone(reply.data)) as Obj | undefined) ?? {};
      this.seqAtLoad = live.configChange.seq;
      this.attempted = false;
      this.serverIssues = [];
      this.general = null;
      this.conflict = null;
      this.loaded = true;
    } catch (e) {
      if (e instanceof ApiFailure && e.code === this.kind.codes.notFound) this.missing = true;
      else this.failure = errorText(e);
    }
  }

  /**
   * "Pin defaults": writes today's default into every setting of this entity that is empty, so a
   * later update that changes a default cannot change what it does. The fill is an unsaved change:
   * Save shows it in the review dialog like any other edit. Returns how many settings it filled.
   */
  pin(): number {
    if (!this.model || !this.node) return 0;
    const filled = pinDefaults(this.model, this.node, this.draft);
    if (filled.length === 0) toasts.show('info', `Nothing to pin: every setting of this ${this.kind.noun} that has a default is set.`);
    else toasts.show('ok', `${filled.length} ${filled.length === 1 ? 'setting' : 'settings'} filled with ${filled.length === 1 ? 'its' : 'their'} default. Review the change and save to keep it.`, 7000);
    return filled.length;
  }

  /** Throws the edits away. */
  discard() {
    if (this.ctx) this.ctx.pendingSources = [];
    this.draft = clone(this.raw);
    if (this.follower && typeof this.raw.id === 'string') this.follower = new IdFollower(this.raw.id);
    this.attempted = false;
    this.serverIssues = [];
    this.general = null;
    this.conflict = null;
    this.blocked = null;
  }

  private openFirstProblem(issues: Issue[]) {
    if (issues.length > 0) this.goTab(this.kind.tabOf(issues[0].path, this.draft));
  }

  /** Asks first: the diff and what saving does to the running channels (a new entity too). */
  review() {
    this.attempted = true;
    this.general = null;
    if (this.blocked) {
      toasts.show('warn', this.blocked);
      return;
    }
    if (this.clientIssues.length > 0) {
      this.openFirstProblem(this.clientIssues);
      toasts.show('warn', `Some settings need attention before the ${this.kind.noun} can be saved.`);
      return;
    }
    if (this.reviewOn) this.reviewing = true;
    else void this.quickSave();
  }

  /** Whether every change is shown in the review dialog first (`ui.review_changes`, default off). */
  get reviewOn(): boolean {
    return reviewChangesOn();
  }

  /**
   * Save without the review dialog: ask the server what the change does first. Problems open the
   * review (it lists them); a rename, or a change that restarts other channels or the whole
   * server, gets a short confirmation; everything else is saved at once.
   */
  private async quickSave() {
    const plan = this.planPath ? await fetchPlan(this.planPath, this.planBody()) : null;
    if (plan?.validation?.valid === false) {
      this.reviewing = true;
      return;
    }
    const high = this.highImpact(plan);
    if (high) {
      this.confirming = high;
      return;
    }
    await this.save();
  }

  /** The confirmation a change needs when review is off; null when it can be saved at once. */
  private highImpact(plan: Plan | null): QuickConfirm | null {
    if (this.renamed) {
      return {
        title: `Rename ${this.id} to ${String(this.mine.id)}?`,
        text: `Viewers on the old address are disconnected and its play URLs stop working. Multiplexes, other streams and EPG mappings that name this ${this.kind.noun} follow the new name.`,
        label: 'Rename',
      };
    }
    const own = [this.id, this.mine.id].filter((x): x is string => typeof x === 'string');
    return impactConfirm(plan);
  }

  async save() {
    if (!this.model || !this.node || !this.editable) return;
    this.attempted = true;
    this.general = null;
    if (this.blocked) {
      toasts.show('warn', this.blocked);
      this.reviewing = false;
      return;
    }
    if (this.clientIssues.length > 0) {
      this.openFirstProblem(this.clientIssues);
      toasts.show('warn', `Some settings need attention before the ${this.kind.noun} can be saved.`);
      this.reviewing = false;
      return;
    }
    this.saving = true;
    this.serverIssues = [];
    const { noun, base } = this.kind;
    const mine = this.mine;
    const body = this.body();
    const quick = !this.reviewOn;
    const diff = { before: this.before, after: this.after };
    this.confirming = null;
    try {
      const rev = this.revision;
      let reply: { data: { id?: string; revision: string }; plan?: unknown };
      if (this.mode === 'new') {
        reply = await api.change('POST', base, rev, body);
      } else if (this.renamed) {
        // One change: the new id, the edited settings and every reference that follows the
        // entity (multiplexes, other streams, EPG mappings).
        reply = await api.change('POST', `${base}/${encodeURIComponent(this.id ?? '')}/rename`, rev, body);
      } else {
        reply = await api.change('PUT', `${base}/${encodeURIComponent(this.id ?? '')}`, rev, body);
      }
      const newId = reply.data.id ?? (mine.id as string);
      const cap = noun.charAt(0).toUpperCase() + noun.slice(1);
      // Other servers that pull a renamed stream follow it by themselves; say which.
      const followers = this.renamed ? followersOf(reply.plan) : [];
      const following =
        followers.length > 0
          ? ` ${serverList(followers)} ${followers.length === 1 ? 'follows' : 'follow'} over the link; the old id works for ${followers.length === 1 ? 'it' : 'them'} until then.`
          : '';
      if (quick && this.mode !== 'new') {
        // No review before: say what happened, with Undo (administrators: config versions) and the diff.
        const plan = (reply.plan ?? null) as Plan | null;
        this.lastChange = diff;
        savedToast(`Saved${impactWords(plan)}.${following}`, {
          before: rev,
          after: reply.data.revision,
          reload: () => this.load(true),
          details: () => {
            this.showLast = true;
          },
        });
      } else {
        toasts.show('ok', this.mode === 'new' ? `${cap} ${newId} created.` : this.renamed ? `${cap} renamed to ${newId}.${following}` : `${cap} ${newId} saved.`);
      }
      this.baseObj = mine;
      this.clean = null;
      if (this.ctx) this.ctx.pendingSources = [];
      this.revision = reply.data.revision;
      if (this.mode === 'new' || this.renamed) {
        window.location.hash = this.kind.hrefOf(newId);
      } else {
        // Stay on the page: read what was stored (secrets come back hidden, defaults filled in).
        this.reviewing = false;
        await this.load(true);
      }
    } catch (e) {
      if (e instanceof ApiFailure) {
        if (e.status === 409 && e.code === 'revision_conflict') {
          this.conflict = { revision: e.revision };
        } else if (this.renamed && (e.status === 404 || e.status === 405) && e.code !== this.kind.codes.notFound) {
          this.general = `This server cannot rename a ${noun} yet. Nothing was renamed.`;
        } else if (e.code === this.kind.codes.exists) {
          this.serverIssues = [{ path: 'id', message: `A ${noun} with this id already exists. Pick another id.` }];
          this.goTab(this.kind.tabOf('id', this.draft));
        } else if (e.code === 'config_invalid' || e.status === 422) {
          this.serverIssues = e.details.map((d) => ({ path: this.kind.relative(d.path), message: d.message }));
          if (this.serverIssues.length === 0) this.general = e.message;
          this.openFirstProblem(this.serverIssues);
        } else if (e.code === 'config_read_only') {
          this.general = 'The configuration is read-only on this server. Nothing was saved.';
        } else if (e.code === this.kind.codes.notFound) {
          this.missing = true;
        } else {
          this.general = e.message;
        }
      } else this.general = errorText(e);
    } finally {
      this.saving = false;
      this.reviewing = false;
    }
  }

  /** Reloads the latest stored version and puts the edits on top of it. Returns whether it worked. */
  async reapply(): Promise<boolean> {
    if (!this.model || !this.node) return false;
    try {
      if (this.mode === 'new') {
        this.revision = await this.freshRevision();
        this.conflict = null;
        toasts.show('info', `Reloaded the config. Your ${this.kind.noun} is unchanged; review it again.`);
        return true;
      }
      const reply = await this.kind.read(this.id ?? '');
      const theirs = (prune(this.model, this.node, clone(reply.data)) as Obj | undefined) ?? {};
      const merged = mergeStream(this.baseObj, this.mine, theirs);
      this.raw = clone(reply.data);
      this.draft = clone(merged.value);
      this.baseObj = theirs;
      this.revision = reply.revision;
      this.seqAtLoad = live.configChange.seq;
      this.conflict = null;
      const parts: string[] = [];
      if (merged.theirs.length > 0) parts.push(`took the latest ${merged.theirs.join(', ')}`);
      if (merged.mine.length > 0) parts.push(`kept your ${merged.mine.join(', ')}`);
      if (merged.clashes.length > 0) parts.push(`both changed ${merged.clashes.join(', ')}: yours were kept`);
      toasts.show(
        merged.clashes.length > 0 ? 'warn' : 'ok',
        `Reloaded revision ${shortRevision(reply.revision)}${parts.length > 0 ? `. ${parts.join('; ')}` : ''}. Review the change against it.`,
        10000,
      );
      return true;
    } catch (e) {
      if (e instanceof ApiFailure && e.code === this.kind.codes.notFound) {
        this.conflict = null;
        this.missing = true;
      } else toasts.show('bad', `Could not reload: ${errorText(e)}`);
      return false;
    }
  }

  /** Reloads, re-applies the edits on the latest version and opens the review against it. */
  async reapplyAndReview() {
    if (await this.reapply()) this.review();
  }
}

/** Tidies a copy for a new entity: no stored secrets, a fresh id and name. */
export function copyOf(data: Obj, from: string): Obj {
  const copy = clearStoredSecrets(data) as Obj;
  copy.id = `${from}-copy`;
  if (typeof copy.name === 'string') copy.name = `${copy.name} (copy)`;
  return copy;
}
