<script lang="ts">
  // A button that asks for confirmation in place: the first click turns it into "Are you sure? Yes / No",
  // which reverts by itself after a few seconds. With `dialog` it asks in a popup instead: the
  // question as the title, `detail` as the text, Cancel and a confirm button named `confirmLabel`.
  import type { Snippet } from 'svelte';
  import Modal from './Modal.svelte';

  let {
    label,
    confirmText = 'Are you sure?',
    busy = false,
    disabled = false,
    danger = false,
    small = false,
    title,
    icon,
    ariaLabel,
    onconfirm,
    dialog = false,
    detail,
    confirmLabel,
  }: {
    label: string;
    confirmText?: string;
    busy?: boolean;
    disabled?: boolean;
    danger?: boolean;
    small?: boolean;
    title?: string;
    icon?: Snippet;
    /** Accessible name when the visible label alone is not enough ("Remove input backup"). */
    ariaLabel?: string;
    onconfirm: () => void;
    /** Ask in a popup dialog rather than in place. */
    dialog?: boolean;
    /** Dialog only: what happens, under the question. */
    detail?: string;
    /** Dialog only: the confirm button (default: the label). */
    confirmLabel?: string;
  } = $props();

  let open = $state(false);

  let asking = $state(false);
  let timer: number | undefined;

  function ask(event: Event) {
    event.stopPropagation();
    if (dialog) {
      open = true;
      return;
    }
    asking = true;
    window.clearTimeout(timer);
    timer = window.setTimeout(() => (asking = false), 4000);
  }

  function answer(event: Event, yes: boolean) {
    event.stopPropagation();
    window.clearTimeout(timer);
    asking = false;
    if (yes) onconfirm();
  }

  $effect(() => () => window.clearTimeout(timer));
</script>

{#if dialog}
  <Modal title={confirmText} bind:open>
    {#if detail}<p class="detail">{detail}</p>{/if}
    {#snippet footer()}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <span class="sp"></span>
      <button
        type="button"
        class="btn {danger ? 'danger solid' : 'primary'}"
        onclick={() => {
          open = false;
          onconfirm();
        }}>{confirmLabel ?? label}</button
      >
    {/snippet}
  </Modal>
{/if}

{#if asking}
  <span class="inline-flex items-center gap-1.5" role="group" aria-label={confirmText}>
    <span class="t-small">{confirmText}</span>
    <button type="button" class="btn danger solid" class:small onclick={(e) => answer(e, true)}>Yes</button>
    <button type="button" class="btn" class:small onclick={(e) => answer(e, false)}>No</button>
  </span>
{:else}
  <button
    type="button"
    class="btn"
    class:danger
    class:small
    {title}
    aria-label={ariaLabel}
    disabled={disabled || busy}
    onclick={ask}
  >
    {#if icon}{@render icon()}{/if}
    {busy ? 'Working' : label}
  </button>
{/if}

<style>
  .detail {
    margin: 0;
  }
  .sp {
    flex: 1;
  }
</style>
