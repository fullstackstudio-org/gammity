<script lang="ts">
  // A button that asks for confirmation in place: the first click turns it into "Are you sure? Yes / No",
  // which reverts by itself after a few seconds.
  import type { Snippet } from 'svelte';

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
  } = $props();

  let asking = $state(false);
  let timer: number | undefined;

  function ask(event: Event) {
    event.stopPropagation();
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
