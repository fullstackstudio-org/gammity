<script lang="ts">
  // "Pin all defaults" (task 18.7): a setting that is left empty follows the default of the version
  // that runs, so an update that changes a default changes what runs. This writes today's default
  // into every empty setting of the whole config as one change, which goes through the review
  // dialog (the diff, the counts per section and what saving does to the running channels). It
  // also lists the settings whose default already changed in a release while the config leaves
  // them empty, with how to keep the old value.
  import { onMount } from 'svelte';
  import { api, ApiFailure, errorText } from '../api';
  import type { ChangedDefaultsView, ConfigView, WriteResult } from '../api-types';
  import { pinCounts, pinDefaults, type Pinned } from '../defaults';
  import { shortRevision } from '../format';
  import { live } from '../live.svelte';
  import { loadSchema } from '../schema';
  import { clone, stableJson } from '../streamedit';
  import { toasts } from '../toast.svelte';
  import ReviewDialog from './ReviewDialog.svelte';

  type Obj = Record<string, unknown>;

  let changed = $state.raw<ChangedDefaultsView['changed']>([]);
  let busy = $state(false);
  let saving = $state(false);
  let reviewing = $state(false);
  let before = $state<Obj>({});
  let after = $state<Obj>({});
  let pinned = $state.raw<Pinned[]>([]);
  let revision = '';
  let failure = $state<string | null>(null);

  const counts = $derived(pinCounts(pinned));

  let rewritten = $state<string | null>(null);

  async function loadChanged() {
    try {
      const view = await api.get<ChangedDefaultsView>('/config/changed-defaults');
      changed = view.changed;
      rewritten = view.rewritten ?? null;
    } catch {
      // An older server has no such list: nothing to show.
      changed = [];
      rewritten = null;
    }
  }
  onMount(() => void loadChanged());

  /** Reads the config and works out what pinning would write; opens the review when it is something. */
  async function start() {
    busy = true;
    failure = null;
    try {
      const model = await loadSchema();
      const reply = await api.read<ConfigView>('/config');
      revision = reply.data.status.revision;
      before = (reply.data.config ?? {}) as Obj;
      const next = clone(before);
      // The sections that are always there (settings, auth, logging, ...) get their defaults even
      // when the file has no such section yet; optional features (cluster, link) only when present.
      const sections = Object.entries(model.root.properties ?? {})
        .filter(([, node]) => {
          const shape = model.shape(node);
          return shape.kind === 'object' && !shape.nullable;
        })
        .map(([key]) => key);
      pinned = pinDefaults(model, model.root, next, sections);
      if (pinned.length === 0) {
        toasts.show('info', 'Nothing to pin: every setting that has a default is set.');
        return;
      }
      after = next;
      reviewing = true;
    } catch (e) {
      failure = errorText(e);
    } finally {
      busy = false;
    }
  }

  async function save() {
    saving = true;
    failure = null;
    try {
      const reply = await api.change<WriteResult>('PUT', '/config', revision, after);
      toasts.show('ok', `Pinned ${pinned.length} ${pinned.length === 1 ? 'default' : 'defaults'} (${shortRevision(reply.data.revision)}).`);
      reviewing = false;
      await loadChanged();
    } catch (e) {
      reviewing = false;
      if (e instanceof ApiFailure && e.code === 'revision_conflict') {
        toasts.show('warn', 'The configuration changed while you were reviewing. Nothing was saved; pin again to review the new state.', 8000);
      } else if (e instanceof ApiFailure && e.details.length > 0) {
        failure = e.details.map((d) => `${d.path}: ${d.message}`).join(' ');
      } else failure = errorText(e);
    } finally {
      saving = false;
    }
  }
</script>

<section class="section" aria-labelledby="defaults-title" data-testid="pin-defaults">
  <h3 id="defaults-title" class="t-section">Defaults</h3>
  <p class="t-small intro">
    A setting you leave empty follows the default of the version that runs. Pinning writes today's default into every
    empty setting, so an update that changes a default does not change what runs. You review the change first.
  </p>
  {#if changed.length > 0}
    <ul class="changed" aria-label="Defaults that changed in a release">
      {#each changed as c (c.path)}
        <li data-changed-default={c.path}>
          <span class="mono path">{c.path}</span>
          <span class="t-small">{c.message}</span>
        </li>
      {/each}
    </ul>
  {/if}
  {#if rewritten}
    <p class="note warn" role="status" data-config-rewritten>
      The last change could not keep the file as written: {rewritten}. Check the settings you had written down.
    </p>
  {/if}
  {#if failure}<p class="note bad" role="alert">{failure}</p>{/if}
  <div class="acts">
    <button type="button" class="btn" data-pin-all disabled={busy || saving || !live.canEditConfig} onclick={() => void start()}>
      {busy ? 'Reading the config' : 'Pin all defaults'}
    </button>
    {#if !live.canEditConfig}<span class="t-small">The configuration cannot be changed from here.</span>{/if}
  </div>
</section>

{#snippet counted()}
  <p class="t-small">
    Writes {pinned.length} {pinned.length === 1 ? 'default' : 'defaults'} into settings that are empty now:
    {#each counts as c, i (c.section)}{i > 0 ? ', ' : ''}<span class="mono">{c.section}</span> {c.count}{/each}.
    Settings that already have a value are not touched.
  </p>
{/snippet}

<ReviewDialog
  bind:open={reviewing}
  title="Pin all defaults"
  verb="Pin defaults"
  before={stableJson(before, 2)}
  after={stableJson(after, 2)}
  planPath="/config/plan"
  planBody={() => after}
  {saving}
  note={counted}
  onconfirm={() => void save()}
/>

<style>
  .intro {
    margin: 0 0 var(--s-2);
    color: var(--ink-2);
    max-width: 70ch;
  }
  .changed {
    list-style: none;
    margin: 0 0 var(--s-3);
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .changed li {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: var(--s-2) var(--s-3);
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  .path {
    font-size: var(--t-meta);
    font-weight: 500;
  }
  .note.bad {
    color: var(--alarm);
    margin: 0 0 var(--s-2);
  }
  .note.warn {
    margin: 0 0 var(--s-2);
    padding: var(--s-2) var(--s-3);
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  .acts {
    display: flex;
    align-items: center;
    gap: var(--s-2);
  }
</style>
