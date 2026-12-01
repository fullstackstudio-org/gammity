<script lang="ts">
  // The state of a transcoder as a coloured dot and a word (colour is never the only signal).
  import { STATE_META, type TranscoderState } from '../../transcode/types';

  let { state }: { state: TranscoderState | 'unsaved' } = $props();

  const meta = $derived(state === 'unsaved' ? { label: 'Not saved yet', tone: 'muted' as const } : STATE_META[state]);
</script>

<span class="st {meta.tone}" data-state={state}>
  <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true">
    {#if meta.tone === 'ok'}
      <circle cx="5" cy="5" r="4.5" fill="currentColor" />
    {:else if meta.tone === 'warn'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.8" />
    {:else if meta.tone === 'bad'}
      <rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" />
    {:else}
      <circle cx="5" cy="5" r="3.2" fill="none" stroke="currentColor" stroke-width="1.4" />
    {/if}
  </svg>
  {meta.label}
</span>

<style>
  .st {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 500;
    font-size: var(--t-body);
    white-space: nowrap;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution);
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--muted);
  }
</style>
