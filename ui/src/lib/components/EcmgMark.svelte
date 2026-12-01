<script lang="ts">
  // State of an ECMG channel as shape plus word, never colour alone: filled circle = open, ring =
  // connecting, square = down, dash = stopped or standby (passive node of a standby pair).
  import type { EcmgStateInfo } from '../api-types';

  let { state, word = true, size = 10 }: { state: EcmgStateInfo; word?: boolean; size?: number } = $props();

  const meta: Record<EcmgStateInfo, { label: string; color: string }> = {
    open: { label: 'Open', color: 'var(--onair)' },
    connecting: { label: 'Connecting', color: 'var(--caution)' },
    down: { label: 'Down', color: 'var(--alarm)' },
    stopped: { label: 'Stopped', color: 'var(--idle)' },
    standby: { label: 'Standby', color: 'var(--idle)' },
  };
  const m = $derived(meta[state]);
</script>

<span class="inline-flex items-center gap-1.5 font-medium whitespace-nowrap" style:color={state === 'stopped' || state === 'standby' ? 'var(--muted)' : m.color} data-ecmg={state}>
  <svg width={size} height={size} viewBox="0 0 10 10" aria-hidden="true" class="shrink-0">
    {#if state === 'open'}
      <circle cx="5" cy="5" r="4.5" fill={m.color} />
    {:else if state === 'connecting'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={m.color} stroke-width="1.8" />
    {:else if state === 'down'}
      <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={m.color} />
    {:else}
      <rect x="0.5" y="4" width="9" height="2" rx="1" fill={m.color} />
    {/if}
  </svg>
  {#if word}{m.label}{:else}<span class="sr-only">{m.label}</span>{/if}
</span>
