<script lang="ts">
  // The review of a bulk config change: the diff of the settings it touches and what saving does
  // to the running channels (the dry run of POST /bulk/{entity}), then one save with If-Match. A
  // change of the config in the meantime is a conflict: the dialog offers to review again.
  import { tick } from 'svelte';
  import type { BulkWrite } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { countOf, previewChange, type BulkBody, type BulkEntity } from '../bulk.svelte';
  import { live } from '../live.svelte';
  import { toasts } from '../toast.svelte';
  import ReviewDialog from './ReviewDialog.svelte';

  let {
    open = $bindable(false),
    entity,
    noun,
    body,
    title,
    done,
    onsaved,
  }: {
    open: boolean;
    entity: BulkEntity;
    /** Singular name of what the change is about, for the messages (`stream`). */
    noun: string;
    body: BulkBody;
    title: string;
    /** What the toast says after saving (`3 streams turned off.`). */
    done: string;
    onsaved: () => void;
  } = $props();

  let revision = $state('');
  let saving = $state(false);
  let conflict = $state(false);
  let problem = $state<string | null>(null);

  // The revision the review is based on: read when the dialog opens, sent as If-Match.
  $effect(() => {
    if (!open) return;
    conflict = false;
    problem = null;
    let alive = true;
    api
      .read('/config')
      .then((r) => {
        if (alive) revision = r.revision;
      })
      .catch((e) => {
        if (alive) problem = errorText(e);
      });
    return () => {
      alive = false;
    };
  });

  const diff = $derived(previewChange(live.configRaw, entity, body));
  const planBody = () => ({ action: body.action, ids: body.ids, tags: body.tags ?? [], category: body.category ?? null });

  async function save() {
    saving = true;
    problem = null;
    try {
      await api.change<BulkWrite>('POST', `/bulk/${entity}`, revision, planBody());
      toasts.show('ok', done);
      open = false;
      onsaved();
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'revision_conflict') conflict = true;
      else if (e instanceof ApiFailure && e.details.length > 0) problem = `${e.message} ${e.details.map((d) => d.message).join(' ')}`;
      else problem = errorText(e);
    } finally {
      saving = false;
    }
  }

  async function again() {
    open = false;
    await tick();
    open = true;
  }
</script>

{#snippet note()}
  {#if conflict}
    <div class="panel alert" role="alert">
      The configuration changed while you were reviewing. Nothing was saved.
      <button type="button" class="btn small" onclick={again}>Review again</button>
    </div>
  {:else if problem}
    <div class="panel alert" role="alert">{problem}</div>
  {/if}
  <p class="t-small">This changes {countOf(body.ids.length, noun)} in one save.</p>
{/snippet}

<ReviewDialog
  bind:open
  {title}
  before={diff.before}
  after={diff.after}
  planPath="/bulk/{entity}/plan"
  {planBody}
  {saving}
  onconfirm={save}
  {note}
/>

<style>
  .alert {
    padding: 8px 12px;
    color: var(--alarm);
    font-size: 14px;
  }
</style>
