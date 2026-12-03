// The editing session of the Transcoders pages: the `transcoders` and `transcode_profiles` of the
// config as a draft, plus the streams a ladder helper adds. Like the settings forms it loads the
// whole config, edits only its own keys and saves the whole config again (`PUT /config`) with the
// revision it was loaded at (If-Match). Saving always goes through the review dialog (the diff and
// the plan of what it restarts); a 409 offers to re-apply the edits on the latest config.

import { api, ApiFailure, errorText } from '../api';
import type { ConfigView, WriteResult } from '../api-types';
import { impactConfirm, reviewChangesOn, type QuickConfirm } from '../directsave';
import { FormContext } from '../form/context.svelte';
import { shortRevision } from '../format';
import { live } from '../live.svelte';
import { fetchPlan } from '../plan';
import { loadSchema, prune, validate, type Issue, type Node, type SchemaModel } from '../schema';
import { clone, mergeDeep, stableJson } from '../streamedit';
import { toasts } from '../toast.svelte';

type Obj = Record<string, unknown>;
type Streams = Obj[];

/** The managed lists that are pruned by the schema. */
const KEYS = ['transcoders', 'transcode_profiles'] as const;

export class TranscodeEdit {
  model = $state.raw<SchemaModel | null>(null);
  ctx = $state.raw<FormContext | null>(null);
  loaded = $state(false);
  failure = $state<string | null>(null);

  /** The whole config as the server showed it (secrets as `***`). */
  config = $state.raw<Obj>({});
  revision = $state('');
  seqAtLoad = $state(0);

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  draft = $state<any>({ transcoders: [], transcode_profiles: [] });
  /** The managed keys as loaded, pruned: what "changed" is measured against and merged from. */
  baseObj = $state.raw<Obj>({});
  /** The streams with the additions of ladders; null while no helper changed them. */
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  draftStreams = $state<any[] | null>(null);
  /** The changes made to the streams, replayed on the latest streams after a conflict. */
  private streamOps: ((streams: Streams) => void)[] = [];

  attempted = $state(false);
  reviewing = $state(false);
  saving = $state(false);
  serverIssues = $state.raw<Issue[]>([]);
  general = $state<string | null>(null);
  conflict = $state<{ revision: string | null } | null>(null);

  readonly editable = $derived(live.canEditConfig);

  /** The streams of the config as stored. */
  readonly storedStreams = $derived<Streams>(((this.config.streams as Streams | undefined) ?? []) as Streams);
  /** The streams as they would be saved. */
  readonly streams = $derived<Streams>(this.draftStreams ?? this.storedStreams);

  /** The pruned draft: what would be saved. */
  readonly mine = $derived.by((): Obj => {
    const m = this.model;
    const out: Obj = {};
    if (!m) return out;
    for (const key of KEYS) {
      const node = m.root.properties?.[key];
      if (!node || this.draft[key] === undefined) continue;
      const v = prune(m, node, clone(this.draft[key]));
      if (v !== undefined) out[key] = v;
    }
    return out;
  });

  readonly streamsChanged = $derived(this.draftStreams !== null && stableJson(this.draftStreams) !== stableJson(this.storedStreams));
  readonly dirty = $derived(stableJson(this.mine) !== stableJson(this.baseObj) || this.streamsChanged);

  /** Number of changed entries, for the bar. */
  readonly changeCount = $derived.by(() => {
    let n = 0;
    for (const key of KEYS) {
      const a = (this.baseObj[key] as Obj[] | undefined) ?? [];
      const b = (this.mine[key] as Obj[] | undefined) ?? [];
      const ids = new Set([...a, ...b].map((e) => String(e.id)));
      for (const id of ids) {
        if (stableJson(a.find((e) => e.id === id)) !== stableJson(b.find((e) => e.id === id))) n += 1;
      }
    }
    if (this.streamsChanged) {
      const a = this.storedStreams;
      const b = this.draftStreams ?? [];
      const ids = new Set([...a, ...b].map((e) => String(e.id)));
      for (const id of ids) {
        if (stableJson(a.find((e) => e.id === id)) !== stableJson(b.find((e) => e.id === id))) n += 1;
      }
    }
    return n;
  });

  readonly clientIssues = $derived.by((): Issue[] => {
    const m = this.model;
    if (!m) return [];
    const out: Issue[] = [];
    for (const key of KEYS) {
      const node = m.root.properties?.[key];
      if (node) out.push(...validate(m, node, this.mine[key], [key]));
    }
    return out;
  });
  readonly shown = $derived<Issue[]>(this.attempted ? [...this.clientIssues, ...this.serverIssues] : this.serverIssues);

  readonly changedElsewhere = $derived(
    live.configChange.seq > this.seqAtLoad &&
      live.configChange.revision !== this.revision &&
      ['file', 'api'].includes(live.configChange.source),
  );

  /** Run in an effect of the page: keeps the form context in step with the session. */
  syncCtx() {
    if (!this.ctx) return;
    this.ctx.issues = this.shown;
    this.ctx.readonly = !this.editable || this.saving;
    this.ctx.plain = !this.editable;
  }

  /** Problems whose path starts with `prefix` (`transcoders[3]`). */
  problemsUnder(prefix: string): number {
    return this.shown.filter((i) => i.path === prefix || i.path.startsWith(`${prefix}.`) || i.path.startsWith(`${prefix}[`)).length;
  }

  /** The list entry index by id, or -1. */
  indexOf(list: 'transcoders' | 'transcode_profiles', id: string): number {
    return ((this.draft[list] ?? []) as Obj[]).findIndex((e) => e.id === id);
  }

  /** The node of an entry of `transcoders` or `transcode_profiles` (its properties give the controls). */
  nodeOf(list: 'transcoders' | 'transcode_profiles'): Node | undefined {
    const m = this.model;
    const node = m?.root.properties?.[list];
    if (!m || !node) return undefined;
    const shape = m.shape(node);
    return shape.item;
  }

  /** The ids of every stream, transcoder and profile in the draft (for free-id checks). */
  streamIds = $derived(this.streams.map((s) => String(s.id)));

  async load() {
    this.failure = null;
    try {
      const m = await loadSchema();
      const reply = await api.read<ConfigView>('/config');
      const cfg = (reply.data.config ?? {}) as Obj;
      this.model = m;
      this.config = cfg;
      this.revision = reply.data.status.revision;
      const picked: Obj = {};
      for (const key of KEYS) picked[key] = clone(cfg[key] ?? []);
      this.draft = picked;
      this.draftStreams = null;
      this.streamOps = [];
      this.baseObj = this.pruneKeys(picked);
      this.seqAtLoad = live.configChange.seq;
      this.attempted = false;
      this.reviewing = false;
      this.serverIssues = [];
      this.general = null;
      this.conflict = null;
      if (!this.ctx) this.ctx = new FormContext(m);
      this.loaded = true;
    } catch (e) {
      this.failure = errorText(e);
    }
  }

  private pruneKeys(source: Obj): Obj {
    const out: Obj = {};
    const m = this.model;
    if (!m) return out;
    for (const key of KEYS) {
      const node = m.root.properties?.[key];
      if (!node || source[key] === undefined) continue;
      const v = prune(m, node, clone(source[key]));
      if (v !== undefined) out[key] = v;
    }
    return out;
  }

  discard() {
    this.draft = { ...clone(this.baseObj), transcoders: clone((this.baseObj.transcoders as Obj[] | undefined) ?? []), transcode_profiles: clone((this.baseObj.transcode_profiles as Obj[] | undefined) ?? []) };
    this.draftStreams = null;
    this.streamOps = [];
    this.attempted = false;
    this.serverIssues = [];
    this.general = null;
    this.conflict = null;
  }

  // ---- changing the draft -----------------------------------------------------------------

  /** Adds an entry to `transcoders` or `transcode_profiles`; returns its index. */
  add(list: 'transcoders' | 'transcode_profiles', entry: Obj): number {
    this.draft[list] = [...(this.draft[list] ?? []), entry];
    return this.draft[list].length - 1;
  }

  /** Removes an entry by id. */
  remove(list: 'transcoders' | 'transcode_profiles', id: string) {
    this.draft[list] = (this.draft[list] as Obj[]).filter((e) => e.id !== id);
  }

  /** Changes the streams: the change is kept so it can be replayed on the latest streams. */
  changeStreams(op: (streams: Streams) => void) {
    const next = clone(this.streams);
    op(next);
    this.draftStreams = next;
    this.streamOps.push(op);
  }

  // ---- saving -----------------------------------------------------------------------------

  /** The whole config with the managed keys replaced by the draft. */
  private body(managed: Obj, streams: Streams | null): Obj {
    const out: Obj = { ...this.config };
    for (const key of KEYS) {
      const v = managed[key] as unknown[] | undefined;
      if (v === undefined || v.length === 0) delete out[key];
      else out[key] = v;
    }
    if (streams) out.streams = streams;
    return out;
  }

  planBody = (): unknown => this.body(this.mine, this.draftStreams);

  /** The text of the review diff: the managed keys (and the streams, when a helper changed them). */
  private text(managed: Obj, streams: Streams | null): string {
    const out: Obj = {};
    for (const key of KEYS) if (managed[key] !== undefined) out[key] = managed[key];
    if (streams) out.streams = streams;
    return stableJson(out, 2);
  }
  get before(): string {
    return this.text(this.baseObj, this.streamsChanged ? this.storedStreams : null);
  }
  get after(): string {
    return this.text(this.mine, this.streamsChanged ? this.draftStreams : null);
  }

  /** Asks first: the diff and what saving does to the running channels. */
  review() {
    this.attempted = true;
    this.general = null;
    if (this.clientIssues.length > 0) {
      toasts.show('warn', 'Some settings need attention before this can be saved.');
      return;
    }
    this.reviewing = true;
  }

  /**
   * The Save button. With review on it opens the review dialog (like `review()`); with review off
   * (`ui.review_changes`, the default) the plan decides: problems open the review, a change that
   * restarts channels returns the confirmation to ask first, and anything else is saved at once.
   * Returns that confirmation, or null when the change was saved or the review was opened.
   */
  async saveOrReview(): Promise<QuickConfirm | null> {
    if (reviewChangesOn()) {
      this.review();
      return null;
    }
    this.attempted = true;
    this.general = null;
    if (this.clientIssues.length > 0) {
      toasts.show('warn', 'Some settings need attention before this can be saved.');
      return null;
    }
    const plan = await fetchPlan('/config/plan', this.planBody());
    if (plan?.validation?.valid === false) {
      this.reviewing = true;
      return null;
    }
    const high = impactConfirm(plan);
    if (high) return high;
    await this.save();
    return null;
  }

  async save() {
    if (!this.model || !this.editable) return;
    this.saving = true;
    this.general = null;
    this.serverIssues = [];
    try {
      const reply = await api.change<WriteResult & { plan?: { summary?: string }; summary?: string }>('PUT', '/config', this.revision, this.planBody());
      const note = reply.data.plan?.summary ?? reply.data.summary;
      toasts.show('ok', `Saved (${shortRevision(reply.data.revision)}).${note ? ` ${note}` : ''}`, note ? 9000 : undefined);
      this.reviewing = false;
      await this.load();
    } catch (e) {
      this.reviewing = false;
      if (e instanceof ApiFailure) {
        if (e.status === 409 && e.code === 'revision_conflict') this.conflict = { revision: e.revision };
        else if (e.code === 'config_invalid' || e.status === 422) {
          this.serverIssues = e.details.map((d) => ({ path: d.path, message: d.message }));
          if (this.serverIssues.length === 0) this.general = e.message;
        } else if (e.code === 'config_read_only') this.general = 'The configuration is read-only on this server. Nothing was saved.';
        else this.general = e.message;
      } else this.general = errorText(e);
    } finally {
      this.saving = false;
    }
  }

  /**
   * Loads the latest config and puts the edits on top of it (the stream changes are replayed on the
   * latest streams). Returns whether it worked.
   */
  async reapply(): Promise<boolean> {
    if (!this.model) return false;
    try {
      const reply = await api.read<ConfigView>('/config');
      const latest = (reply.data.config ?? {}) as Obj;
      const picked: Obj = {};
      for (const key of KEYS) picked[key] = clone(latest[key] ?? []);
      const theirs = this.pruneKeys(picked);
      const merged = mergeDeep(this.baseObj, this.mine, theirs);
      this.config = latest;
      this.revision = reply.data.status.revision;
      this.baseObj = theirs;
      const value = clone(merged.value);
      this.draft = { transcoders: value.transcoders ?? [], transcode_profiles: value.transcode_profiles ?? [] };
      const ops = this.streamOps;
      this.draftStreams = null;
      this.streamOps = [];
      for (const op of ops) this.changeStreams(op);
      this.seqAtLoad = live.configChange.seq;
      this.conflict = null;
      toasts.show(
        merged.clashes.length > 0 ? 'warn' : 'ok',
        `Reloaded revision ${shortRevision(this.revision)}.${merged.clashes.length > 0 ? ` Both changed ${merged.clashes.join(', ')}: yours were kept.` : ''} Review the change against it.`,
        10000,
      );
      return true;
    } catch (e) {
      toasts.show('bad', `Could not reload: ${errorText(e)}`);
      return false;
    }
  }

  /** Reloads the latest config, re-applies the edits and opens the review against it. */
  async reapplyAndReview() {
    if (await this.reapply()) this.review();
  }
}
