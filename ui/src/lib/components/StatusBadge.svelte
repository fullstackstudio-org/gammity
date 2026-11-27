<script lang="ts">
  import type { StreamState } from '../api-types';

  let { status }: { status: StreamState } = $props();

  const meta: Record<StreamState, { label: string; color: string }> = {
    onair: { label: 'On air', color: 'var(--ok)' },
    error: { label: 'Fout', color: 'var(--bad)' },
    off: { label: 'Uit', color: 'var(--muted)' },
    starting: { label: 'Starten', color: 'var(--info)' },
  };
  const m = $derived(meta[status]);
</script>

<span
  class="inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-xs font-semibold whitespace-nowrap"
  style:color={m.color}
  style:background="color-mix(in srgb, {m.color} 14%, transparent)"
>
  <span class="size-1.5 rounded-full" style:background={m.color} aria-hidden="true"></span>
  {m.label}
</span>
