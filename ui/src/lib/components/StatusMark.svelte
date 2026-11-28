<script lang="ts">
  // Status as shape plus word, never colour alone: filled circle = online, ring = waiting,
  // square = error, dash = off, dashed ring = idle (on demand).
  import type { StreamState } from '../api-types';

  let {
    status,
    word = true,
    size = 10,
  }: { status: StreamState; word?: boolean; size?: number } = $props();

  const meta: Record<StreamState, { label: string; color: string }> = {
    onair: { label: 'Online', color: 'var(--onair)' },
    starting: { label: 'Waiting', color: 'var(--caution)' },
    error: { label: 'Error', color: 'var(--alarm)' },
    off: { label: 'Off', color: 'var(--idle)' },
    idle: { label: 'Idle (on demand)', color: 'var(--idle)' },
  };
  const m = $derived(meta[status]);
</script>

<span class="inline-flex items-center gap-1.5 font-medium whitespace-nowrap" style:color={status === 'off' || status === 'idle' ? 'var(--muted)' : m.color}>
  <svg width={size} height={size} viewBox="0 0 10 10" aria-hidden="true" class="shrink-0">
    {#if status === 'onair'}
      <circle cx="5" cy="5" r="4.5" fill={m.color} />
    {:else if status === 'starting'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={m.color} stroke-width="1.8" />
    {:else if status === 'idle'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={m.color} stroke-width="1.6" stroke-dasharray="2.6 2" />
    {:else if status === 'error'}
      <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={m.color} />
    {:else}
      <rect x="0.5" y="4" width="9" height="2" rx="1" fill={m.color} />
    {/if}
  </svg>
  {#if word}{m.label}{:else}<span class="sr-only">{m.label}</span>{/if}
</span>
