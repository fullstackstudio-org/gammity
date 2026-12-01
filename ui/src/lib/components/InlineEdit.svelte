<script lang="ts">
  // A summary line that turns into its key fields in place ("11778 V 27500 · DVB-S2" becomes the
  // tuning fields), with Save (which goes through the review dialog of the page) and Cancel.
  // The caller owns the values; this component only switches between the two views.
  import type { Snippet } from 'svelte';
  import Icon from './Icon.svelte';

  let {
    editing = $bindable(false),
    label,
    disabled = false,
    busy = false,
    saveLabel = 'Save',
    onsave,
    oncancel,
    summary,
    children,
  }: {
    editing?: boolean;
    /** Accessible name of the edit button ("Edit tuning"). */
    label: string;
    disabled?: boolean;
    busy?: boolean;
    saveLabel?: string;
    onsave: () => void;
    oncancel?: () => void;
    /** The line shown while not editing. */
    summary: Snippet;
    /** The key fields shown while editing. */
    children: Snippet;
  } = $props();

  function cancel() {
    editing = false;
    oncancel?.();
  }

  function keys(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.stopPropagation();
      cancel();
    }
  }
</script>

{#if editing}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="ie edit sunk" onkeydown={keys}>
    <div class="fields">{@render children()}</div>
    <div class="act">
      <button type="button" class="btn ghost" onclick={cancel}>Cancel</button>
      <button type="button" class="btn primary" disabled={busy} onclick={onsave}>{busy ? 'Saving' : saveLabel}</button>
    </div>
  </div>
{:else}
  <div class="ie view">
    <div class="sum">{@render summary()}</div>
    <button type="button" class="btn ghost small" {disabled} aria-label={label} title={label} onclick={() => (editing = true)}>
      <Icon name="edit" size={15} /> Edit
    </button>
  </div>
{/if}

<style>
  .view {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    min-width: 0;
  }
  .sum {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .edit {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding: var(--s-4);
  }
  .fields {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
    gap: var(--s-4);
    align-items: start;
  }
  .act {
    display: flex;
    justify-content: flex-end;
    gap: var(--s-2);
  }
</style>
