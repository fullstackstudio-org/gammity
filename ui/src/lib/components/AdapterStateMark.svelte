<script lang="ts">
  // State of a DVB adapter as shape plus word, never colour alone: filled circle = locked, ring =
  // tuning, dashed ring = scanning, square = needs attention, dash = off. Same shapes and colours
  // as the stream states (StatusMark).
  import type { AdapterRunState } from '../api-types';
  import { STATE_META } from '../adapters';

  let { state, word = true, size = 10 }: { state: AdapterRunState; word?: boolean; size?: number } = $props();

  const m = $derived(STATE_META[state]);
</script>

<span
  class="inline-flex items-center gap-1.5 font-medium whitespace-nowrap"
  data-state={state}
  style:color={state === 'disabled' ? 'var(--ink-2)' : m.color}
>
  <svg width={size} height={size} viewBox="0 0 10 10" aria-hidden="true" class="shrink-0">
    {#if m.shape === 'dot'}
      <circle cx="5" cy="5" r="4.5" fill={m.color} />
    {:else if m.shape === 'ring'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={m.color} stroke-width="1.8" />
    {:else if m.shape === 'dashed'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={m.color} stroke-width="1.6" stroke-dasharray="2.6 2" />
    {:else if m.shape === 'square'}
      <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={m.color} />
    {:else}
      <rect x="0.5" y="4" width="9" height="2" rx="1" fill={m.color} />
    {/if}
  </svg>
  {#if word}{m.label}{:else}<span class="sr-only">{m.label}</span>{/if}
</span>
