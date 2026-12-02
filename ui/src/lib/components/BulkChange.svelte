<script lang="ts">
  // The review of a bulk config change: the diff of the settings it touches and what saving does
  // to the running channels (the dry run of POST /bulk/{entity}), then one save with If-Match. A
  // change of the config in the meantime is a conflict: the dialog offers to review again.
  import { tick } from 'svelte';
  import type { BulkWrite } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { countOf, previewChange, type BulkBody, type BulkEntity } from '../bulk.svelte';
  import { previewEdit } from '../bulkedit';
  import { previewFallback } from '../bulkfallback';
  import { changeCount, diffLines } from '../diff';
  import DiffView from './DiffView.svelte';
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
    leftOut = [],
  }: {
    open: boolean;
    entity: BulkEntity;
    /** Singular name of what the change is about, for the messages (`stream`). */
    noun: string;
    body: BulkBody;
    title: string;
    /** What the toast says after saving (`3 streams turned off.`). */
    done: string;
    onsaved: (result: BulkWrite) => void;
    /** Streams the page left out before asking (derived streams, a recipe's skips), with the reason. */
    leftOut?: { id: string; reason: string }[];
  } = $props();

  let revision = $state('');
  /** The config the revision belongs to: the diff is measured against this read, not the live copy. */
  let snapshot = $state.raw<unknown>(null);
  let saving = $state(false);
  let conflict = $state(false);
  let problem = $state<string | null>(null);
  /** The server refuses this edit already (an output clash, nothing matched): why. */
  let refused = $state<string | null>(null);

  // The revision the review is based on: read when the dialog opens together with the config the
  // diff is built from, and sent as If-Match.
  $effect(() => {
    if (!open) return;
    conflict = false;
    problem = null;
    let alive = true;
    api
      .read<{ config: unknown }>('/config')
      .then((r) => {
        if (!alive) return;
        revision = r.revision;
        snapshot = r.data.config;
      })
      .catch((e) => {
        if (alive) problem = errorText(e);
      });
    return () => {
      alive = false;
    };
  });

  // `edit` and `set_fallback` change streams one by one: one diff per stream, and the server's
  // refusal shown at once.
  const isFallback = $derived(body.action === 'set_fallback');
  const isEdit = $derived(body.action === 'edit' || isFallback);
  const diff = $derived(isEdit ? { before: '', after: '' } : previewChange(snapshot ?? live.configRaw, entity, body));
  // A bulk edit shows one diff per stream, collapsed with the number of changed lines.
  const perStream = $derived(
    isEdit
      ? (isFallback && body.preview
          ? previewFallback(snapshot ?? live.configRaw, body.ids, body.preview)
          : previewEdit(snapshot ?? live.configRaw, body.ids, body.operations ?? [])
        ).map((p) => {
          const lines = diffLines(p.before, p.after);
          return { ...p, ...changeCount(lines) };
        })
      : [],
  );
  const changed = $derived(perStream.filter((p) => p.added + p.removed > 0));
  const planBody = () => ({
    action: body.action,
    ids: body.ids,
    tags: body.tags ?? [],
    category: body.category ?? null,
    ...(body.action === 'edit' ? { operations: body.operations ?? [], on_missing: body.on_missing ?? 'skip' } : {}),
    ...(isFallback ? { fallback: body.fallback } : {}),
  });

  // The review only shows a plan the server gives; a refusal (409, 422) is shown here instead.
  $effect(() => {
    refused = null;
    if (!open || !isEdit) return;
    let alive = true;
    api.post(`/bulk/${entity}/plan`, planBody()).catch((e) => {
      if (alive && e instanceof ApiFailure) refused = e.message;
    });
    return () => {
      alive = false;
    };
  });

  async function save() {
    saving = true;
    problem = null;
    try {
      const result = await api.change<BulkWrite>('POST', `/bulk/${entity}`, revision, planBody());
      toasts.show('ok', done);
      open = false;
      onsaved(result.data);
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
  {:else if refused}
    <div class="panel alert" role="alert">{refused}</div>
  {/if}
  <p class="t-small">This changes {countOf(body.ids.length, noun)} in one save.</p>
  {#if leftOut.length > 0}
    <div class="panel left" role="note">
      <strong>{countOf(leftOut.length, noun)} left out</strong>
      <ul>
        {#each leftOut as l (l.id)}<li><span class="mono">{l.id}</span>: {l.reason}</li>{/each}
      </ul>
    </div>
  {/if}
{/snippet}

{#snippet diffs()}
  {#if changed.length === 0}
    <p class="t-small">No stream changes with these operations.</p>
  {:else}
    {#each changed as p (p.id)}
      <details class="stream">
        <summary>
          <span class="mono">{p.id}</span>
          <span class="num plus">+{p.added}</span>
          <span class="num minus">-{p.removed}</span> lines
        </summary>
        <DiffView before={p.before} after={p.after} label="Changes of {p.id}" flat />
      </details>
    {/each}
    {#if changed.length < perStream.length}
      <p class="t-small">{countOf(perStream.length - changed.length, 'stream')} would not change.</p>
    {/if}
  {/if}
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
  blocked={refused !== null}
  diff={isEdit ? diffs : undefined}
/>

<style>
  .stream {
    margin: 0 0 6px;
    border: 1px solid var(--line);
    border-radius: 6px;
  }
  .stream summary {
    display: flex;
    gap: 10px;
    align-items: baseline;
    padding: 6px 12px;
    cursor: pointer;
    font-size: 13.5px;
  }
  .plus {
    color: var(--onair);
    font-weight: 600;
  }
  .minus {
    color: var(--alarm);
    font-weight: 600;
  }
  .left {
    padding: 8px 12px;
    font-size: 13.5px;
  }
  .left ul {
    margin: 4px 0 0;
    padding-left: 18px;
    color: var(--muted);
  }
  .alert {
    padding: 8px 12px;
    color: var(--alarm);
    font-size: 14px;
  }
</style>
