<script lang="ts">
  // State of an EPG source or export as shape plus word, never colour alone: filled circle = ok,
  // ring = waiting, square = failed.
  let {
    state,
    labels = { ok: 'Loaded', pending: 'Waiting', error: 'Failed' },
  }: {
    state: 'ok' | 'pending' | 'error';
    labels?: { ok: string; pending: string; error: string };
  } = $props();

  const color = $derived(state === 'ok' ? 'var(--onair)' : state === 'error' ? 'var(--alarm)' : 'var(--caution)');
</script>

<span class="inline-flex items-center gap-1.5 font-medium whitespace-nowrap" style:color>
  <svg width="11" height="11" viewBox="0 0 10 10" aria-hidden="true" class="shrink-0">
    {#if state === 'ok'}
      <circle cx="5" cy="5" r="4.5" fill={color} />
    {:else if state === 'pending'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={color} stroke-width="1.8" />
    {:else}
      <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={color} />
    {/if}
  </svg>
  {labels[state]}
</span>
