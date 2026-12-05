<script lang="ts" module>
  import type { Snippet } from 'svelte';
  import type { Node as SchemaNode, SchemaModel as Model } from '../lib/schema';

  /** What a section that draws its own body gets to work with (the EPG pages). */
  export interface BodyApi {
    /** The edited keys of the section; `draft.epg` for EPG. */
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    readonly draft: any;
    readonly model: Model;
    readonly editable: boolean;
    readonly saving: boolean;
    readonly dirty: boolean;
    /** The schema node of the object at a dotted path (`epg.sources`), when there is one. */
    nodeAt(path: string): SchemaNode | undefined;
    /** Saves the change the way Save does (with review on: opens the review dialog first). */
    review(): void;
    /** Drops the unsaved edits and loads the config again. */
    revert(): void;
  }
</script>

<script lang="ts">
  // One category of the Settings area as a form, drawn from the config schema. It loads the whole
  // config, edits only the keys of its category and saves the whole config again (PUT /config)
  // with the revision it was loaded at (If-Match). Secrets stay "***" unless typed over (the
  // server puts the stored value back). Saving first shows the diff and, when the server can plan
  // the change, what it does to the running channels. A 409 offers to re-apply the edits on the
  // latest config; problems from the server (422) appear at their fields.
  import { onDestroy, onMount, tick } from 'svelte';
  import { describePath } from '../lib/pathlabel';
  import type { ConfigView, WriteResult } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { capacityPlaceholder } from '../lib/cluster';
  import { toasts } from '../lib/toast.svelte';
  import { shortRevision } from '../lib/format';
  import { knownClientIssues, knownPlayerIssues } from '../lib/clients';
  import { fetchPlan, type Plan } from '../lib/plan';
  import { impactConfirm, impactWords, removalConfirm, removedEntries, reviewChangesOn, savedToast, type QuickConfirm } from '../lib/directsave';
  import QuickSaveDialogs from '../lib/components/QuickSaveDialogs.svelte';
  import { emptySecretRows, isPlainEmpty, loadSchema, prune, validate, type Issue, type Node, type SchemaModel } from '../lib/schema';
  import { keysFor, managedKeys, type Group, type Section } from '../lib/settings';
  import { settingsGuard } from '../lib/settingsguard.svelte';
  import { availableTests, runTests, type TestSpec } from '../lib/settingstest';
  import { clone, mergeDeep, stableJson } from '../lib/streamedit';
  import { hasValue } from '../lib/streamkeys';
  import { FormContext } from '../lib/form/context.svelte';
  import FormScope from '../lib/form/FormScope.svelte';
  import { pendingRenames, rememberIds, restoreIds, type IdRename } from '../lib/form/renames';
  import Field from '../lib/form/Field.svelte';
  import FormSection from '../lib/form/FormSection.svelte';
  import { fieldHelp } from '../lib/form/labels';
  import UpdatesBlock from '../lib/components/UpdatesBlock.svelte';
  import GeoIpBlock from '../lib/components/GeoIpBlock.svelte';
  import CapabilitiesPanel from '../lib/components/transcode/CapabilitiesPanel.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import FeatureList from '../lib/components/FeatureList.svelte';
  import QualitySettings from '../lib/components/QualitySettings.svelte';
  import FailoverSettings from '../lib/components/FailoverSettings.svelte';
  import ExporterStatus from '../lib/components/ExporterStatus.svelte';
  import HookStatus from '../lib/components/HookStatus.svelte';
  import HookScripts from '../lib/components/HookScripts.svelte';
  import { settingsHref } from '../lib/router.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';
  import SaveButtons from '../lib/components/SaveButtons.svelte';
  import TestResult, { type TestOutcome } from '../lib/components/TestResult.svelte';

  type Obj = Record<string, unknown>;

  let {
    section,
    body,
    onsaved,
  }: {
    section: Section;
    /** A section that draws its own body instead of its groups. */
    body?: Snippet<[BodyApi]>;
    /** Called after a save went through and the config was loaded again. */
    onsaved?: (config: Obj) => void;
  } = $props();

  const api_ = {
    get draft() {
      return draft;
    },
    get model() {
      return model as SchemaModel;
    },
    get editable() {
      return editable;
    },
    get saving() {
      return saving;
    },
    get dirty() {
      return dirty;
    },
    nodeAt: (path: string) => nodeAt(path),
    review: () => {
      testRequested = false;
      void startReview();
    },
    revert: () => revert(),
  } satisfies BodyApi;

  const keys = $derived(managedKeys(section));

  // The link settings fill themselves in: their placeholders show what an empty field stands
  // for (the effective defaults of GET /api/v1/link, live).
  $effect(() => {
    if (section.key !== 'link') return;
    live.watchLink();
    return () => live.unwatchLink();
  });
  /** A setting that only applies in another mode: the link's SRT port outside the automatic mode. */
  function hiddenByMode(group: Group, key: string): boolean {
    if (group.path !== 'link' || key !== 'srt_port') return false;
    const port = getAt('link.srt_port');
    // An old `srt_port: 0` (off) stays visible so it can be cleared.
    return ((getAt('link.srt') as string | undefined) ?? 'auto') !== 'auto' && (port === undefined || port === null);
  }

  /** The placeholder of a setting whose default the server derives, if any. */
  function derivedPlaceholder(path: string): string | undefined {
    const link = live.link;
    if (path === 'link.id') return link?.default_id ? `Default: ${link.default_id}` : undefined;
    if (path === 'link.advertise') return link?.default_advertise ? `Default: ${link.default_advertise}` : 'For example https://origin.example:8443';
    if (path === 'link.srt_port') {
      if (link?.srt?.automatic && link.srt.port != null) return `Automatic: ${link.srt.port}`;
      return 'Automatic';
    }
    return undefined;
  }
  const plainGroups = $derived(body ? [] : (section.groups ?? []));

  let model = $state.raw<SchemaModel | null>(null);
  let ctx = $state.raw<FormContext | null>(null);
  let failure = $state<string | null>(null);

  /** The whole config as the server showed it (secrets as `***`). */
  let config = $state.raw<Obj>({});
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let draft = $state<any>({});
  /** The managed keys as loaded, pruned: what "changed" is measured against and merged from. */
  let baseObj = $state.raw<Obj>({});
  let revision = $state('');
  let restart = $state.raw<string[]>([]);
  let seqAtLoad = $state(0);

  /** The id every entry of an id list had when the form was loaded (what a rename is measured against). */
  let originals = new WeakMap<object, string>();
  /** Ids edited in this form: the references to them are rewritten by the server on review. */
  const renames = $derived(pendingRenames(draft, originals));
  /** The whole config with the references of renamed ids rewritten, once a review asked for it. */
  let rewritten = $state.raw<Obj | null>(null);
  let rewrittenRefs = $state.raw<string[]>([]);
  /** The renames the rewrite was made for: sent with the save, so the server restores the secrets of a renamed entry from the entry it was. */
  let rewrittenRenames = $state.raw<IdRename[]>([]);

  let attempted = $state(false);
  let reviewing = $state(false);
  let saving = $state(false);
  let serverIssues = $state.raw<Issue[]>([]);
  let general = $state<string | null>(null);
  let conflict = $state<{ revision: string | null } | null>(null);

  /** Review off (`ui.review_changes`): a change with a wide impact asks first in a short confirmation. */
  let confirming = $state<QuickConfirm | null>(null);
  /** The last change saved without review, for its Details. */
  let lastChange = $state.raw<{ before: string; after: string } | null>(null);
  let showLast = $state(false);
  const editable = $derived(live.canEditConfig);

  /** The test endpoints this server has for the entries of this section (none: plain Save). */
  let tests = $state.raw<TestSpec[]>([]);
  let testRequested = false;
  let testing = $state(false);
  let outcomes = $state.raw<TestOutcome[]>([]);

  function pruned(source: Obj): Obj {
    const out: Obj = {};
    if (!model) return out;
    for (const key of keys) {
      const node = model.root.properties?.[key];
      if (!node) continue;
      if (source[key] === undefined) continue;
      const v = prune(model, node, clone(source[key]));
      if (v === undefined) continue;
      // An empty section the form opened (`cluster: {}`) is no section, unless the config requires it.
      if (isPlainEmpty(v) && !(model.root.required ?? []).includes(key)) continue;
      out[key] = v;
    }
    return out;
  }

  const mine = $derived(model ? pruned(draft) : {});
  const dirty = $derived(stableJson(mine) !== stableJson(baseObj));
  const clientIssues = $derived.by<Issue[]>(() => {
    const m = model;
    if (!m) return [];
    const out: Issue[] = [];
    for (const key of keys) {
      const node = m.root.properties?.[key];
      if (!node) continue;
      out.push(...validate(m, node, mine[key], [key]));
      out.push(...emptySecretRows(m, node, draft[key], [key]));
    }
    out.push(...clientListIssues);
    return out;
  });
  // The known clients are checked while typing (an address that is not one, a name used twice),
  // not only after a first attempt to save.
  const clientListIssues = $derived<Issue[]>(
    keys.includes('settings')
      ? [
          ...knownClientIssues((mine.settings as Obj | undefined)?.known_clients),
          ...knownPlayerIssues((mine.settings as Obj | undefined)?.known_players),
        ]
      : [],
  );
  const shown = $derived<Issue[]>(attempted ? [...clientIssues, ...serverIssues] : [...clientListIssues, ...serverIssues]);

  $effect(() => {
    if (ctx) {
      ctx.issues = shown;
      ctx.options = { 'auth-backends': backendIds.map((value) => ({ value })) };
      ctx.readonly = !editable || saving;
    }
  });
  $effect(() => {
    settingsGuard.dirty = dirty;
  });
  onDestroy(() => (settingsGuard.dirty = false));

  const changedElsewhere = $derived(
    live.configChange.seq > seqAtLoad &&
      live.configChange.revision !== revision &&
      ['file', 'api'].includes(live.configChange.source),
  );

  async function load() {
    failure = null;
    try {
      const m = await loadSchema();
      const reply = await api.read<ConfigView>('/config');
      model = m;
      config = (reply.data.config ?? {}) as Obj;
      revision = reply.data.status.revision;
      restart = reply.data.restart_required ?? [];
      const picked: Obj = {};
      for (const key of keys) if (config[key] !== undefined) picked[key] = clone(config[key]);
      draft = picked;
      originals = new WeakMap();
      rememberIds(draft, originals);
      rewritten = null;
      baseObj = pruned(picked);
      seqAtLoad = live.configChange.seq;
      attempted = false;
      reviewing = false;
      serverIssues = [];
      general = null;
      conflict = null;
      confirming = null;
      const context = new FormContext(m);
      if (section.key === 'cluster') {
        // An empty capacity shows the link speed the node detected: the value that counts.
        context.placeholderFor = (path) => capacityPlaceholder(path, draft.cluster?.nodes, live.cluster?.overview?.nodes);
        // Zones and node ids offered by the zone, node and transport selectors follow the unsaved edit; the rest
        // of the config (the hooks a balancer can ask) is the saved one.
        context.draftConfig = () => ({ ...(live.configRaw as object), ...draft });
      }
      ctx = context;
    } catch (e) {
      failure = errorText(e);
    }
  }

  onMount(() => {
    void load();
    void availableTests(section.key).then((found) => (tests = found));
    document.documentElement.style.setProperty('--toast-bottom', '84px');
    const warn = (e: BeforeUnloadEvent) => {
      if (dirty) e.preventDefault();
    };
    window.addEventListener('beforeunload', warn);
    return () => {
      window.removeEventListener('beforeunload', warn);
      document.documentElement.style.removeProperty('--toast-bottom');
    };
  });

  // ---- reading and writing the draft by path ----------------------------------------------

  const segs = (path: string) => path.split('.').filter((p) => p !== '');
  function getAt(path: string): unknown {
    let cur: unknown = draft;
    for (const s of segs(path)) {
      if (cur === null || typeof cur !== 'object') return undefined;
      cur = (cur as Obj)[s];
    }
    return cur;
  }
  function setAt(path: string, value: unknown) {
    const parts = segs(path);
    let cur = draft as Obj;
    for (const s of parts.slice(0, -1)) {
      if (cur[s] === null || typeof cur[s] !== 'object') cur[s] = {};
      cur = cur[s] as Obj;
    }
    const last = parts[parts.length - 1];
    if (value === undefined) delete cur[last];
    else cur[last] = value;
  }

  /** The schema node of the object at `path` (empty: the whole config). */
  function nodeAt(path: string): Node | undefined {
    if (!model) return undefined;
    let node: Node = model.root;
    for (const s of segs(path)) {
      const next = model.shape(node).node.properties?.[s];
      if (!next) return undefined;
      node = next;
    }
    return node;
  }

  function propsOf(group: Group): Record<string, Node> {
    const node = nodeAt(group.path);
    return node && model ? (model.shape(node).node.properties ?? {}) : {};
  }

  function drawn(group: Group): string[] {
    const props = propsOf(group);
    return keysFor(group, Object.keys(props)).filter((k) => k !== '$schema' && k !== 'version' && !hiddenByMode(group, k));
  }

  const join = (group: Group, key: string) => (group.path === '' ? key : `${group.path}.${key}`);

  /** Whether the list at `path` has no entry yet (also while the setting is absent). */
  const listEmpty = (path: string) => {
    const v = getAt(path);
    return !Array.isArray(v) || v.length === 0;
  };

  /** The advanced groups that sit under this group's "More options" (`parent` names its title). */
  function moreOf(group: Group): Group[] {
    if (!group.title) return [];
    return (section.groups ?? []).filter((g) => g.parent === group.title && drawn(g).length > 0);
  }

  /** How many settings of a group hold a value (shown on a closed "More options"). */
  function changedIn(group: Group): number {
    return drawn(group).filter((k) => hasValue(getAt(join(group, k)))).length;
  }

  /** How many problems lie in the settings of a group (they open its "More options"). */
  function problemsIn(group: Group): number {
    return drawn(group).reduce((n, k) => n + (ctx?.under(join(group, k)) ?? 0), 0);
  }

  const backendIds = $derived.by<string[]>(() => {
    const list = ((draft?.auth?.backends ?? []) as { id?: string }[]).map((b) => b?.id ?? '').filter((x) => x !== '');
    return list;
  });

  // ---- saving ------------------------------------------------------------------------------

  /** The whole config with this category's keys replaced by the form's. */
  function fullBody(): Obj {
    const body: Obj = { ...config };
    for (const key of keys) {
      if (mine[key] === undefined) delete body[key];
      else body[key] = mine[key];
    }
    return body;
  }

  /** What a save sends: the form, with the references of renamed ids rewritten when there are any. */
  const reviewBody = (): Obj => (rewritten ? { ...rewritten, renames: rewrittenRenames } : fullBody());

  /** The config as it was loaded: the base of the full diff of a rename. */
  function fullBefore(): Obj {
    const body: Obj = { ...config };
    for (const key of keys) {
      if (baseObj[key] === undefined) delete body[key];
      else body[key] = baseObj[key];
    }
    return body;
  }

  async function startReview() {
    attempted = true;
    general = null;
    if (clientIssues.length > 0) {
      toasts.show('warn', 'Some settings need attention before this can be saved.');
      return;
    }
    rewritten = null;
    rewrittenRefs = [];
    if (renames.length > 0) {
      // The server knows which settings refer to an id (softcam ids in `descramble`, backend ids
      // in `play.backend`, ...) and rewrites them; the review then shows the whole change.
      try {
        const reply = await api.post<{ config: Obj; references: string[] }>('/config/rename-id', {
          renames,
          own: false,
          config: fullBody(),
        });
        rewritten = reply.config;
        rewrittenRefs = reply.references;
        rewrittenRenames = renames;
      } catch (e) {
        general = `The references to the renamed ids could not be updated: ${errorText(e)}`;
        return;
      }
    }
    if (reviewChangesOn()) reviewing = true;
    else await quickSave();
  }

  /** Whether a save goes without the review dialog: review is off (`ui.review_changes`). */
  const direct = () => !reviewChangesOn();

  /**
   * Save without the review dialog: ask the server what the change does first. Problems open the
   * review (it lists them); a rename, a removed entry, or a change that restarts more than one
   * channel or gammity itself gets a short confirmation; everything else is saved at once.
   */
  async function quickSave() {
    const plan = await fetchPlan('/config/plan', reviewBody());
    if (plan?.validation?.valid === false) {
      reviewing = true;
      return;
    }
    if (renames.length > 0) {
      confirming = {
        title: 'Rename?',
        text: `Renames ${renameNote(renames)}.${rewrittenRefs.length > 0 ? ` The settings that refer to it follow: ${rewrittenRefs.join(', ')}.` : ''}`,
        label: 'Save and rename',
      };
      return;
    }
    const removed = removedEntries(baseObj, mine);
    if (removed.length > 0) {
      confirming = removalConfirm(removed);
      return;
    }
    const high = impactConfirm(plan);
    if (high) {
      confirming = high;
      return;
    }
    await save();
  }

  /** Where renamed ids were followed, for the review dialog. */
  const renameNote = (r: IdRename[]) =>
    r.map((x) => `${x.kind.replace('_', ' ')} ${x.old} to ${x.new}`).join(', ');

  async function save() {
    if (!model || !editable) return;
    saving = true;
    general = null;
    serverIssues = [];
    const quick = direct();
    const rev = revision;
    const diff = {
      before: rewritten ? stableJson(fullBefore(), 2) : stableJson(baseObj, 2),
      after: rewritten ? stableJson(rewritten, 2) : stableJson(mine, 2),
    };
    confirming = null;
    try {
      const reply = await api.change<WriteResult & { plan?: { summary?: string }; summary?: string }>('PUT', '/config', rev, reviewBody());
      if (quick) {
        // No review before: say what happened, with Undo (administrators: config versions) and the diff.
        lastChange = diff;
        savedToast(`Saved${impactWords((reply.data.plan ?? null) as unknown as Plan | null)}.`, {
          before: rev,
          after: reply.data.revision,
          reload: async () => {
            await load();
            onsaved?.(config);
          },
          details: () => (showLast = true),
        });
      } else {
        const note = reply.data.plan?.summary ?? reply.data.summary;
        toasts.show('ok', `Saved (${shortRevision(reply.data.revision)}).${note ? ` ${note}` : ''}`, note ? 9000 : undefined);
      }
      await load();
      onsaved?.(config);
      if (testRequested) await testSaved();
    } catch (e) {
      reviewing = false;
      if (e instanceof ApiFailure) {
        if (e.status === 409 && e.code === 'revision_conflict') {
          conflict = { revision: e.revision };
        } else if (e.code === 'config_invalid' || e.status === 422) {
          serverIssues = e.details.map((d) => ({ path: d.path, message: d.message }));
          if (serverIssues.length === 0) general = e.message;
        } else if (e.code === 'config_read_only') {
          general = 'The configuration is read-only on this server. Nothing was saved.';
        } else general = e.message;
      } else general = errorText(e);
    } finally {
      saving = false;
    }
  }

  /** Tests the entries of the saved config (Save & test) and shows each answer under the form. */
  async function testSaved() {
    testRequested = false;
    testing = true;
    outcomes = [];
    try {
      outcomes = await runTests(tests, config);
      if (outcomes.length === 0) toasts.show('info', 'Nothing to test: this section has no entries yet.');
      else if (outcomes.every((o) => o.ok)) toasts.show('ok', `Test passed (${outcomes.length}).`);
      else toasts.show('warn', 'Saved, but a test failed. See the results under the form.', 9000);
    } finally {
      testing = false;
    }
  }

  function saveAndTest() {
    testRequested = true;
    void startReview();
  }

  /**
   * Loads the latest config and puts the edits of this category on top of it: the body is the latest
   * config plus this category's own changed keys, never the stale whole config. Returns whether it worked.
   */
  async function reapply(): Promise<boolean> {
    if (!model) return false;
    try {
      const reply = await api.read<ConfigView>('/config');
      const latest = (reply.data.config ?? {}) as Obj;
      const theirs = pruned(latest);
      const merged = mergeDeep(baseObj, mine, theirs);
      // The ids edited in this form stay renames of the entries they were: remembered again on the merged draft.
      const pending = renames;
      config = latest;
      draft = clone(merged.value);
      originals = new WeakMap();
      restoreIds(draft, originals, pending);
      rewritten = null;
      rewrittenRefs = [];
      baseObj = theirs;
      revision = reply.data.status.revision;
      restart = reply.data.restart_required ?? [];
      seqAtLoad = live.configChange.seq;
      conflict = null;
      const parts: string[] = [];
      if (merged.theirs.length > 0) parts.push(`took the latest ${merged.theirs.join(', ')}`);
      if (merged.mine.length > 0) parts.push(`kept your ${merged.mine.join(', ')}`);
      if (merged.clashes.length > 0) parts.push(`both changed ${merged.clashes.join(', ')}: yours were kept`);
      toasts.show(
        merged.clashes.length > 0 ? 'warn' : 'ok',
        `Reloaded revision ${shortRevision(revision)}${parts.length > 0 ? `. ${parts.join('; ')}` : ''}. Review the change against it.`,
        10000,
      );
      return true;
    } catch (e) {
      toasts.show('bad', `Could not reload: ${errorText(e)}`);
      return false;
    }
  }

  /** Reloads the latest config, puts this category's edits on it and opens the review against it. */
  async function reloadAndReview() {
    if (await reapply()) await startReview();
  }

  function revert() {
    void load();
  }
</script>

<div class="form">
  <ReadOnlyNote />

  {#if restart.length > 0}
    <div class="note" role="status">
      <Icon name="warn" size={16} />
      <span><strong>Restart needed.</strong> These settings only apply after gammity restarts: <span class="mono">{restart.join(', ')}</span></span>
    </div>
  {/if}

  {#if failure}
    <div class="panel alert">Could not open the settings: {failure}</div>
  {:else if !model || !ctx}
    <div class="panel alert muted" aria-busy="true">Loading the settings.</div>
  {:else}
    {#if changedElsewhere && !conflict}
      <div class="banner" role="status">
        <Icon name="warn" size={16} />
        <span><strong>The configuration changed.</strong> Reload to see the latest version.</span>
        {#if dirty}
          <ConfirmButton small label="Reload" confirmText="Discard your edits and reload?" onconfirm={revert} />
        {:else}
          <button type="button" class="btn small" onclick={revert}>Reload</button>
        {/if}
      </div>
    {/if}

    {#if conflict}
      <div class="panel conflict" role="alert">
        <h2>The configuration changed since you opened this form</h2>
        <p>
          Someone else saved a change{conflict.revision ? ` (revision ${shortRevision(conflict.revision)})` : ''}, or the file was edited on disk.
          Nothing was saved.
        </p>
        <div class="acts">
          <button type="button" class="btn primary" onclick={reloadAndReview}>Reload and re-apply</button>
          <button type="button" class="btn" onclick={() => (conflict = null)}>Keep editing</button>
        </div>
        <p class="t-small">
          Reload and re-apply loads the latest version, keeps the settings you changed and applies them on top of it. Other sections stay as they are now.
        </p>
      </div>
    {/if}

    {#if general}
      <div class="panel alert" role="alert">{general}</div>
    {/if}

    {#if shown.length > 0 && (attempted || serverIssues.length > 0)}
      <div class="panel problems" role="alert">
        <strong>{shown.length} {shown.length === 1 ? 'problem' : 'problems'} to fix</strong>
        <ul>
          {#each shown.slice(0, 8) as issue, i (i)}
            <li><strong>{issue.path ? describePath(issue.path, live.configRaw) : 'Settings'}</strong> {issue.message}</li>
          {/each}
          {#if shown.length > 8}<li class="t-small">and {shown.length - 8} more.</li>{/if}
        </ul>
      </div>
    {/if}

    <form
      class="body"
      novalidate
      onsubmit={(e) => {
        e.preventDefault();
        testRequested = false;
        void startReview();
      }}
    >
      {#snippet fieldsView(group: Group, ks: string[])}
        {#if model}
          {@const single = ks.length === 1}
          {@const one = single ? model.shape(propsOf(group)[ks[0]]) : null}
          {@const bare = single && one?.kind === 'object' && !one.nullable}
          {@const entries = single && one?.kind === 'array' && !!one.item && ['object', 'union'].includes(model.shape(one.item).kind)}
          {@const scalar = single && !bare && !entries}
          <!-- A list with nothing in it: the empty state is the only list UI, and the list's own Add button is its action. -->
          {@const emptied = !!group.empty && entries && listEmpty(join(group, ks[0]))}
          {#if emptied && group.empty}
            <EmptyState art={group.empty.art} title={group.empty.title} text={group.empty.text} />
          {/if}
          <div class={emptied ? 'one emptied' : bare || entries ? 'one' : 'fs-grid'}>
            {#each ks as key (key)}
              {@const p = join(group, key)}
              {@const k = model.shape(propsOf(group)[key]).kind}
              <div class:fs-wide={!scalar && (k === 'array' || k === 'object' || k === 'union')} data-setting={p}>
                {#if p === 'ui.features'}
                  <FeatureList
                    value={getAt(p) as Record<string, boolean | undefined> | undefined}
                    muxCount={((getAt('multiplexes') as unknown[] | undefined) ?? []).length}
                    transcoderCount={((getAt('transcoders') as unknown[] | undefined) ?? []).length}
                    readonly={!editable || saving}
                    onchange={(name, next) => setAt(`${p}.${name}`, next)}
                    path={p}
                  />
                {:else if p === 'settings.hook_scripts'}
                  <!-- The script switch is set in the config file only: shown, never edited. -->
                  <HookScripts />
                {:else if p === 'settings.failover'}
                  <FailoverSettings
                    bind:value={() => getAt(p) as Obj | undefined, (v) => setAt(p, v)}
                    path={p}
                    scope="global"
                    readonly={!editable || saving}
                  />
                {:else if p === 'settings.quality'}
                  <QualitySettings
                    bind:value={() => getAt(p) as Obj | undefined, (v) => setAt(p, v)}
                    path={p}
                    scope="global"
                    props={model.shape(propsOf(group)[key]).node.properties ?? {}}
                    readonly={!editable || saving}
                  />
                {:else}
                <Field
                  node={propsOf(group)[key]}
                  bind:value={() => getAt(p), (v) => setAt(p, v)}
                  path={p}
                  exclude={p === 'descramble' ? ['none'] : []}
                  label={scalar && group.title && !group.intro ? group.title : undefined}
                  placeholder={derivedPlaceholder(p)}
                  help={fieldHelp(p)}
                  headless={entries && !!group.title}
                  bare={bare}
                />
                {#if p === 'cluster.id' && getAt(p) && getAt(p) !== (baseObj as any)?.cluster?.id}
                  <p class="id-note">Changing the node name needs a restart.</p>
                {:else if p === 'link.id' && getAt('cluster.id')}
                  <p class="id-note ok">Other servers see this node as {getAt('link.id') || live.link?.default_id || 'its node name'}; each node of the cluster has its own link name.</p>
                {/if}
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      {/snippet}

      {#snippet sectionView(group: Group)}
        {@const ks = drawn(group)}
        {@const extra = moreOf(group)}
        {#if ks.length > 0 && model && group.collapsed && extra.length === 0}
          <!-- Expert settings in a section of their own: the title and sentence, the settings under its "More options". -->
          <FormSection
            title={group.title ?? section.title}
            intro={group.intro}
            moreChanged={changedIn(group)}
            moreProblems={problemsIn(group)}
            moreKey={`settings:${section.key}:${group.title ?? ''}`}
            more={collapsedView}
          >
            {#snippet children()}{/snippet}
          </FormSection>
          {#snippet collapsedView()}{@render fieldsView(group, ks)}{/snippet}
        {:else if ks.length > 0 && model}
          <!-- A group never shows only a "More options" toggle: an advanced group with no group above it shows its settings directly (unless it is `collapsed`). -->
            <FormSection
              title={group.title ?? section.title}
              intro={group.see ? seeView : group.intro}
              moreChanged={extra.reduce((n, g) => n + changedIn(g), 0)}
              moreProblems={extra.reduce((n, g) => n + problemsIn(g), 0)}
              moreKey={`settings:${section.key}:${group.title ?? ''}`}
              more={extra.length > 0 ? moreView : undefined}
            >
              {#if group.lead === 'updates'}<UpdatesBlock />{:else if group.lead === 'hardware'}<CapabilitiesPanel />{:else if group.lead === 'geoip'}<GeoIpBlock />{:else if group.lead === 'hooks'}<HookStatus />{/if}
              {@render fieldsView(group, ks)}
            </FormSection>
            {#snippet seeView()}
              <span class="see">
                <span>{group.intro}</span>
                <span>{group.see?.before}{#each group.see?.links ?? [] as l (l.section)}{' '}<a href={settingsHref(l.section)}>{l.label}</a>{l.after ?? ''}{/each}</span>
              </span>
            {/snippet}
            {#snippet moreView()}
              <div class="more-groups">
                {#each extra as g (g.title)}
                  <div class="more-group">
                    {#if extra.length > 1 || g.intro}
                      {#if extra.length > 1}<h4>{g.title}</h4>{/if}
                      {#if g.intro}<p class="intro">{g.intro}</p>{/if}
                    {/if}
                    {@render fieldsView(g, drawn(g))}
                  </div>
                {/each}
              </div>
            {/snippet}
        {/if}
      {/snippet}

      {#key ctx}
        <FormScope {ctx}>
          {#if body}
            {@render body(api_)}
          {/if}
          {#if !body}
            <div class="fs-list">
              <!-- The groups people use first, then the advanced groups that have no group to sit under. -->
              {#each plainGroups as group, gi (gi)}
                {#if !group.advanced}{@render sectionView(group)}{/if}
              {/each}
              {#each plainGroups as group, gi (gi)}
                {#if group.advanced && !group.parent}{@render sectionView(group)}{/if}
              {/each}
            </div>
          {/if}
        </FormScope>
      {/key}

      {#if testing || outcomes.length > 0}
        <section class="results" aria-label="Test results">
          <h3>Test results</h3>
          {#if testing}<TestResult running />{/if}
          {#each outcomes as result, i (i)}
            <TestResult {result} />
          {/each}
        </section>
      {/if}

      {#if editable}
        <footer class="bar">
          <span class="t-small">{#if saving}Saving.{:else if testing}Testing.{:else if dirty}You have unsaved changes.{:else}No changes.{/if}</span>
          <span class="sp"></span>
          <button type="button" class="btn" disabled={!dirty || saving} onclick={revert}>Revert</button>
          <SaveButtons
            onsave={() => {
              testRequested = false;
              void startReview();
            }}
            ontest={tests.length > 0 ? saveAndTest : undefined}
            busy={saving}
            {testing}
            disabled={!dirty}
          />
        </footer>
      {/if}
    </form>

    {#snippet renamedNote()}
      <p class="rename-note">
        Renames {renameNote(renames)}.
        {#if rewrittenRefs.length >= 1}
          The settings that refer to it follow in the same change: <span class="mono">{rewrittenRefs.join(', ')}</span>.
        {:else}
          Nothing else refers to it.
        {/if}
      </p>
    {/snippet}
    <ReviewDialog
      bind:open={reviewing}
      before={rewritten ? stableJson(fullBefore(), 2) : stableJson(baseObj, 2)}
      after={rewritten ? stableJson(rewritten, 2) : stableJson(mine, 2)}
      planPath="/config/plan"
      planBody={reviewBody}
      {saving}
      note={rewritten ? renamedNote : undefined}
      onconfirm={() => save()}
      describe={(path) => ({ label: describePath(path, live.configRaw), go: () => void tick().then(() => window.setTimeout(() => ctx?.focus(path), 60)) })}
    />
    <QuickSaveDialogs
      bind:confirm={confirming}
      {saving}
      onsave={() => save()}
      ondetails={() => (reviewing = true)}
      last={lastChange}
      bind:showLast
    />
  {/if}

  {#if section.key === 'alerts'}
    <ExporterStatus />
  {/if}
</div>

<style>
  .see {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .id-note {
    margin: 6px 0 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--warn);
  }
  .id-note.ok {
    color: var(--ink-2);
  }
  .rename-note {
    margin: 0 0 8px;
    font-size: 14px;
  }
  .alert {
    padding: 14px 16px;
    color: var(--alarm);
  }
  .alert.muted {
    color: var(--muted);
  }
  .note,
  .banner {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    padding: var(--s-2) var(--s-3);
    border-radius: var(--r-control);
    background: var(--warn-tint);
    font-size: var(--t-body);
  }
  .conflict {
    padding: 14px 18px;
    border-color: var(--warn);
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .conflict h2 {
    font-size: 16px;
    font-weight: 600;
  }
  .conflict p {
    margin: 0;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .problems {
    padding: 12px 16px;
    border-color: var(--alarm);
  }
  .problems ul {
    margin: 6px 0 0;
    padding-left: 18px;
    font-size: 13.5px;
  }
  .form {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  /* Advanced groups under one "More options": a small heading each, with space between. */
  .more-groups {
    display: flex;
    flex-direction: column;
    gap: var(--s-6);
  }
  .more-group {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .more-group h4 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
    color: var(--ink);
  }
  .intro {
    margin: 0;
    color: var(--ink-2);
    font-size: var(--t-meta);
    max-width: 70ch;
  }
  .one {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  /* A list with nothing in it: the empty state's own sentence replaces the list's "No entries yet." line, its Add button is the action. */
  .emptied :global(.none) {
    display: none;
  }
  .emptied :global(.addrow) {
    justify-content: center;
    margin-top: 0;
  }
  .emptied :global(.addrow .btn) {
    background: var(--navy);
    border-color: var(--navy);
    color: var(--on-navy);
  }
  .emptied :global(.addrow .btn:hover:not(:disabled)) {
    background: var(--navy-hover);
    border-color: var(--navy-hover);
  }
  /* The empty state sits close above its own Add button. */
  .body :global(.empty:has(+ .emptied)) {
    padding-bottom: var(--s-2);
  }
  .results {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .results h3 {
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  /* The save bar belongs to the page: a band at the bottom with one hairline, never floating over fields. */
  .bar {
    position: sticky;
    bottom: 0;
    z-index: 5;
    display: flex;
    align-items: center;
    gap: var(--s-2);
    margin: var(--s-2) calc(var(--page-pad-x) * -1) 0;
    padding: var(--s-3) var(--page-pad-x);
    border-top: 1px solid var(--line);
    background: var(--paper);
  }
  .sp {
    flex: 1;
  }
  @media (max-width: 900px) {
    .bar {
      margin-inline: calc(var(--s-4) * -1);
      padding-inline: var(--s-4);
      flex-wrap: wrap;
    }
  }
</style>
