<script lang="ts">
  // The bar that appears at the bottom of an entity page while settings are edited: how many
  // changes are unsaved, Discard, and Review & save (Create when the entity is new). It also holds
  // the review dialog with the diff and the impact plan, and keeps messages above itself.
  import { onMount } from 'svelte';
  import type { EditSession } from '../editsession.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import ReviewDialog from './ReviewDialog.svelte';

  let { s, createLabel = 'Create' }: { s: EditSession; createLabel?: string } = $props();

  const creating = $derived(s.mode === 'new');
  const visible = $derived(s.editable && s.loaded && (creating || s.dirty));
  const count = $derived(s.changes.length);

  // Messages sit above the bar instead of covering its buttons.
  $effect(() => {
    if (!visible) return;
    document.documentElement.style.setProperty('--toast-bottom', '84px');
    return () => document.documentElement.style.removeProperty('--toast-bottom');
  });

  onMount(() => {
    const warn = (e: BeforeUnloadEvent) => {
      if (s.dirty) e.preventDefault();
    };
    window.addEventListener('beforeunload', warn);
    return () => window.removeEventListener('beforeunload', warn);
  });
</script>

{#if visible}
  <div class="bar" role="region" aria-label="Unsaved changes">
    <span class="count" aria-live="polite">
      {#if s.saving}
        Saving.
      {:else if creating}
        New {s.kind.noun}{s.dirty ? ` · ${count} ${count === 1 ? 'change' : 'changes'}` : ''}
      {:else}
        <strong class="num">{count}</strong> unsaved {count === 1 ? 'change' : 'changes'}
      {/if}
    </span>
    <span class="sp"></span>
    {#if creating}
      <a class="btn" href="#/{s.kind.base.slice(1)}">Cancel</a>
      <button type="button" class="btn primary" disabled={s.saving} onclick={() => s.review()}>
        {s.saving ? 'Saving' : `${createLabel} ${s.kind.noun}`}
      </button>
    {:else}
      <ConfirmButton
        label="Discard"
        confirmText="Discard all unsaved changes?"
        disabled={s.saving}
        onconfirm={() => s.discard()}
      />
      <button type="button" class="btn primary" disabled={s.saving} onclick={() => s.review()}>
        {s.saving ? 'Saving' : 'Review & save'}
      </button>
    {/if}
  </div>
{/if}

{#snippet renameNote()}
  {#each s.newSources as src (src.id)}
    <p class="renamed">
      <strong>New EPG source {src.id}</strong> ({String(src.url ?? src.path ?? '')}) is added in the same change.
    </p>
  {/each}
  {#if s.renamed}
    <p class="renamed">
      <strong>{s.id} becomes {s.mine.id}.</strong> Viewers on the old address are disconnected and its play URLs stop working.
      The server updates multiplexes, other streams and EPG mappings that name this {s.kind.noun}.
    </p>
  {/if}
{/snippet}

<ReviewDialog
  bind:open={s.reviewing}
  before={s.before}
  after={s.after}
  planPath={s.planPath}
  planBody={s.planBody}
  saving={s.saving}
  onconfirm={() => s.save()}
  note={renameNote}
  describe={s.describe}
/>

<style>
  .bar {
    position: sticky;
    bottom: 12px;
    z-index: 20;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px 10px;
    margin-top: 8px;
    padding: 10px 14px;
    border: 1px solid color-mix(in srgb, var(--caution) 55%, var(--line));
    border-radius: 10px;
    background: var(--surface);
    box-shadow: var(--shadow-pop);
    font-size: 14px;
  }
  .count strong {
    font-weight: 600;
  }
  .sp {
    flex: 1;
  }
  .renamed {
    margin: 0;
    font-size: 14px;
  }
</style>
