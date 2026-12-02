<script lang="ts">
  // The sticky footer of an entity page: how many changes are unsaved, Discard, and Save (Create
  // when the entity is new; Save stays grey until something changed). With review on
  // (`ui.review_changes`) Save opens the review dialog with the diff and the impact plan; off (the
  // default) it saves at once and a message offers Undo and Details, and only a rename or a change
  // that restarts other channels asks first, in a short plain confirmation. A `remove` snippet
  // puts a destructive button (Delete) on the left. Messages are kept above the footer.
  import { onMount, type Snippet } from 'svelte';
  import type { EditSession } from '../editsession.svelte';
  import { reviewKind, reviewNote } from '../transcode/inline';
  import ConfirmButton from './ConfirmButton.svelte';
  import ReviewDialog from './ReviewDialog.svelte';
  import DiffView from './DiffView.svelte';
  import Modal from './Modal.svelte';

  let { s, createLabel = 'Create', remove }: { s: EditSession; createLabel?: string; remove?: Snippet } = $props();

  const creating = $derived(s.mode === 'new');
  const visible = $derived(s.loaded && (s.editable || (remove !== undefined && !creating)));
  const count = $derived(s.changes.length);
  /** A stream whose transcoding is switched on, off or changed: the review says what that does. */
  const transcodeNote = $derived(s.kind.noun === 'stream' ? reviewNote(reviewKind(s.baseObj, s.mine)) : []);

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
  <div class="bar" class:dirty={s.dirty} role="region" aria-label="Unsaved changes">
    {#if remove && !creating}<div class="left">{@render remove()}</div>{/if}
    <span class="count" aria-live="polite">
      {#if s.saving}
        Saving.
      {:else if creating}
        New {s.kind.noun}{s.dirty ? ` · ${count} ${count === 1 ? 'change' : 'changes'}` : ''}
      {:else if s.dirty}
        <strong class="num">{count}</strong> unsaved {count === 1 ? 'change' : 'changes'}
      {:else}
        <span class="quiet">No changes</span>
      {/if}
    </span>
    <span class="sp"></span>
    {#if s.editable}
      {#if creating}
        <a class="btn" href="#/{s.kind.base.slice(1)}">Cancel</a>
        <button type="button" class="btn primary" disabled={s.saving} onclick={() => s.review()}>
          {s.saving ? 'Saving' : `${createLabel} ${s.kind.noun}`}
        </button>
      {:else}
        <button
          type="button"
          class="btn"
          data-pin-defaults
          disabled={s.saving}
          title="Write the default of every empty setting into this {s.kind.noun}, so an update cannot change it. You review the change before it is saved."
          onclick={() => s.pin()}
        >Pin defaults</button>
        {#if s.dirty}
          <ConfirmButton
            label="Discard"
            confirmText="Discard all unsaved changes?"
            disabled={s.saving}
            onconfirm={() => s.discard()}
          />
        {/if}
        <button type="button" class="btn primary" disabled={s.saving || !s.dirty} onclick={() => s.review()}>
          {s.saving ? 'Saving' : 'Save'}
        </button>
      {/if}
    {/if}
  </div>
{/if}

{#snippet renameNote()}
  {#if transcodeNote.length > 0}
    <div class="renamed" data-testid="transcode-note">
      {#each transcodeNote as line (line)}<p>{line}</p>{/each}
    </div>
  {/if}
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

<Modal title={s.confirming?.title ?? 'Save?'} open={s.confirming !== null} onclose={() => (s.confirming = null)}>
  <p class="plain">{s.confirming?.text}</p>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (s.confirming = null)}>Cancel</button>
    <button
      type="button"
      class="btn ghost"
      onclick={() => {
        s.confirming = null;
        s.reviewing = true;
      }}>Details</button
    >
    <span class="sp"></span>
    <button type="button" class="btn primary" disabled={s.saving} onclick={() => s.save()}>{s.confirming?.label ?? 'Save'}</button>
  {/snippet}
</Modal>

<Modal title="The saved change" bind:open={s.showLast} wide>
  {#if s.lastChange}<DiffView before={s.lastChange.before} after={s.lastChange.after} />{/if}
  {#snippet footer()}
    <span class="sp"></span>
    <button type="button" class="btn primary" onclick={() => (s.showLast = false)}>Done</button>
  {/snippet}
</Modal>

<ReviewDialog
  bind:open={s.reviewing}
  title={creating ? `${createLabel} ${s.kind.noun}` : 'Review the changes'}
  verb={creating ? `${createLabel} ${s.kind.noun}` : 'Save'}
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
  .plain {
    margin: 0;
  }
  .bar {
    position: sticky;
    bottom: 0;
    z-index: 20;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px 10px;
    margin: auto calc(var(--page-pad-x) * -1) -32px;
    padding: 12px var(--page-pad-x);
    border-top: 1px solid var(--line);
    background: var(--surface);
    font-size: 13.5px;
  }
  .bar.dirty {
    box-shadow: 0 -2px 0 color-mix(in srgb, var(--caution) 55%, var(--line));
  }
  @media (max-width: 640px) {
    .bar {
      margin-inline: calc(var(--s-4) * -1);
      padding-inline: var(--s-4);
    }
  }
  .left {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .count strong {
    font-weight: 600;
  }
  .quiet {
    color: var(--muted);
  }
  .sp {
    flex: 1;
  }
  .renamed {
    margin: 0;
    font-size: 14px;
  }
  .renamed p {
    margin: 0 0 4px;
  }
</style>
