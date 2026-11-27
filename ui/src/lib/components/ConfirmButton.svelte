<script lang="ts">
  // A button that asks for confirmation in place: the first click turns it into "Zeker? Ja / Nee",
  // which reverts by itself after a few seconds.
  let {
    label,
    shortLabel,
    confirmText = 'Zeker?',
    busy = false,
    disabled = false,
    danger = false,
    title,
    onconfirm,
  }: {
    label: string;
    /** Shown instead of `label` below the xl breakpoint (narrow tables). */
    shortLabel?: string;
    confirmText?: string;
    busy?: boolean;
    disabled?: boolean;
    danger?: boolean;
    title?: string;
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
  <span class="inline-flex items-center gap-1" role="group" aria-label={confirmText}>
    <span class="text-xs text-muted">{confirmText}</span>
    <button type="button" class="btn danger" onclick={(e) => answer(e, true)}>Ja</button>
    <button type="button" class="btn" onclick={(e) => answer(e, false)}>Nee</button>
  </span>
{:else}
  <button
    type="button"
    class="btn"
    class:danger
    {title}
    aria-label={label}
    disabled={disabled || busy}
    onclick={ask}
  >
    {#if busy}
      …
    {:else if shortLabel}
      <span class="xl:hidden">{shortLabel}</span><span class="hidden xl:inline">{label}</span>
    {:else}
      {label}
    {/if}
  </button>
{/if}
