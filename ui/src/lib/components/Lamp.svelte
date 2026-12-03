<script lang="ts">
  // One status lamp: the shape of StatusMark without the word, for places where the word is
  // somewhere else (the counts and the lamp strip of the status board, a row's first column).
  // Always decorative: put a label on the element that holds it.
  import type { MarkState } from './StatusMark.svelte';

  let { state, size = 10 }: { state: MarkState; size?: number } = $props();

  const colors: Record<MarkState, string> = {
    onair: 'var(--onair)',
    degraded: 'var(--warn)',
    starting: 'var(--wait)',
    idle: 'var(--wait)',
    no_input: 'var(--off)',
    error: 'var(--alarm)',
    off: 'var(--off)',
  };
  const c = $derived(colors[state]);
</script>

<svg width={size} height={size} viewBox="0 0 10 10" aria-hidden="true" class="lamp-shape">
  {#if state === 'onair'}
    <circle cx="5" cy="5" r="4.5" fill={c} />
  {:else if state === 'degraded'}
    <circle cx="5" cy="5" r="3.9" fill="none" stroke={c} stroke-width="1.4" />
    <path d="M5 1.1a3.9 3.9 0 0 1 0 7.8z" fill={c} />
  {:else if state === 'starting'}
    <circle cx="5" cy="5" r="3.6" fill="none" stroke={c} stroke-width="1.8" />
  {:else if state === 'idle' || state === 'no_input'}
    <circle cx="5" cy="5" r="3.6" fill="none" stroke={c} stroke-width="1.6" stroke-dasharray="2.6 2" />
  {:else if state === 'error'}
    <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={c} />
  {:else}
    <rect x="0.5" y="4" width="9" height="2" rx="1" fill={c} />
  {/if}
</svg>

<style>
  .lamp-shape {
    display: block;
    flex-shrink: 0;
  }
</style>
