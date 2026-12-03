<script lang="ts">
  // The two small dialogs of saving without review (`ui.review_changes` off): the plain
  // confirmation of a change with a wide impact (Cancel, Details opens the full review, Save), and
  // the read-only diff of the change just saved (Details of the message after a save).
  import type { QuickConfirm } from '../directsave';
  import DiffView from './DiffView.svelte';
  import Modal from './Modal.svelte';

  let {
    confirm = $bindable(null),
    saving = false,
    onsave,
    ondetails,
    last = null,
    showLast = $bindable(false),
  }: {
    confirm: QuickConfirm | null;
    saving?: boolean;
    onsave: () => void;
    /** Opens the full review of the change instead of the confirmation. */
    ondetails: () => void;
    /** The change saved last, for its Details. */
    last?: { before: string; after: string } | null;
    showLast: boolean;
  } = $props();
</script>

<Modal title={confirm?.title ?? 'Save?'} open={confirm !== null} onclose={() => (confirm = null)}>
  <p class="plain">{confirm?.text}</p>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (confirm = null)}>Cancel</button>
    <button
      type="button"
      class="btn ghost"
      onclick={() => {
        // The review opens before the confirmation closes, so the caller can tell Details from Cancel.
        ondetails();
        confirm = null;
      }}>Details</button
    >
    <span class="sp"></span>
    <button type="button" class="btn primary" disabled={saving} onclick={onsave}>{confirm?.label ?? 'Save'}</button>
  {/snippet}
</Modal>

<Modal title="The saved change" bind:open={showLast} wide>
  {#if last}<DiffView before={last.before} after={last.after} />{/if}
  {#snippet footer()}
    <span class="sp"></span>
    <button type="button" class="btn primary" onclick={() => (showLast = false)}>Done</button>
  {/snippet}
</Modal>

<style>
  .plain {
    margin: 0;
  }
  .sp {
    flex: 1;
  }
</style>
