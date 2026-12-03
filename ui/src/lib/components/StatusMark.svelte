<script lang="ts" module>
  import type { StreamState } from '../api-types';

  /** The five stream states plus "degraded" (on air with problems). */
  export type MarkState = StreamState | 'degraded';
</script>

<script lang="ts">
  // Status as shape plus word, never colour alone: filled dot = on air, half dot = degraded,
  // ring = waiting, dashed ring = idle (on demand), filled square = error, dash = off. The
  // words are the existing ones; the "off air" rename comes with the page packages.
  let {
    status,
    word = true,
    size = 10,
    label,
  }: {
    status: MarkState;
    word?: boolean;
    size?: number;
    /** Another word for the state ("Off air" for a stream; adapters and softcams keep "Error"). */
    label?: string;
  } = $props();

  const meta: Record<MarkState, { label: string; color: string }> = {
    onair: { label: 'Online', color: 'var(--onair)' },
    degraded: { label: 'Degraded', color: 'var(--warn)' },
    starting: { label: 'Waiting', color: 'var(--wait)' },
    error: { label: 'Error', color: 'var(--alarm)' },
    off: { label: 'Disabled', color: 'var(--off)' },
    idle: { label: 'Idle (on demand)', color: 'var(--wait)' },
    no_input: { label: 'No input', color: 'var(--ink-3)' },
  };
  const m = $derived(meta[status]);
</script>

<span class="mark narrow" style:color={status === 'off' ? 'var(--ink-2)' : m.color}>
  <svg width={size} height={size} viewBox="0 0 10 10" aria-hidden="true">
    {#if status === 'onair'}
      <circle cx="5" cy="5" r="4.5" fill={m.color} />
    {:else if status === 'degraded'}
      <circle cx="5" cy="5" r="3.9" fill="none" stroke={m.color} stroke-width="1.4" />
      <path d="M5 1.1a3.9 3.9 0 0 1 0 7.8z" fill={m.color} />
    {:else if status === 'starting'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={m.color} stroke-width="1.8" />
    {:else if status === 'idle' || status === 'no_input'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={m.color} stroke-width="1.6" stroke-dasharray="2.6 2" />
    {:else if status === 'error'}
      <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={m.color} />
    {:else}
      <rect x="0.5" y="4" width="9" height="2" rx="1" fill={m.color} />
    {/if}
  </svg>
  {#if word}{label ?? m.label}{:else}<span class="sr-only">{label ?? m.label}</span>{/if}
</span>

<style>
  .mark {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 500;
    white-space: nowrap;
  }
  svg {
    flex-shrink: 0;
  }
</style>
