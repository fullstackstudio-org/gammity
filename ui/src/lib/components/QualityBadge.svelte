<script lang="ts">
  // Picture and audio quality of a stream at a glance: black, frozen or silent (and loud or
  // quiet). Streams that are fine or not monitored show nothing. Shape and word, never colour
  // alone.
  import type { QualityBadge, QualityState } from '../api-types';
  import Icon from './Icon.svelte';

  let {
    quality,
    word = true,
    size = 14,
  }: { quality: QualityBadge | null | undefined; word?: boolean; size?: number } = $props();

  type Shown = Exclude<QualityState, 'ok' | 'unavailable'>;
  const meta: Record<Shown, { icon: string; label: string; title: string; tone: string }> = {
    black: { icon: 'warn', label: 'Black', title: 'The picture is black', tone: 'bad' },
    frozen: { icon: 'warn', label: 'Frozen', title: 'The picture is frozen', tone: 'bad' },
    silent: { icon: 'warn', label: 'Silent', title: 'An audio track is silent', tone: 'bad' },
    loud: { icon: 'warn', label: 'Loud', title: 'An audio track is louder than the target range', tone: 'warn' },
    quiet: { icon: 'warn', label: 'Quiet', title: 'An audio track is quieter than the target range', tone: 'warn' },
  };
  const m = $derived(
    quality && quality.state !== 'ok' && quality.state !== 'unavailable' ? meta[quality.state] : null,
  );
  const since = $derived(
    quality?.since_ms ? ` since ${new Date(quality.since_ms).toLocaleTimeString()}` : '',
  );
</script>

{#if m}
  <span class="q {m.tone}" title="{m.title}{since}" data-quality={quality?.state}>
    <Icon name={m.icon} {size} />
    {#if word}<span>{m.label}</span>{:else}<span class="sr-only">{m.label}</span>{/if}
  </span>
{/if}

<style>
  .q {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-weight: 600;
    font-size: 12px;
    white-space: nowrap;
  }
  .warn {
    color: var(--caution);
  }
  .bad {
    color: var(--alarm);
  }
</style>
