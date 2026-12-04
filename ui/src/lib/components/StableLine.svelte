<script lang="ts">
  // One compact line about the stable mode and the fetching of an input: the delay buffer, the
  // retry rate, the mirror in use and, with redundant sources, which one delivered last. The
  // details are in the title (hover) so the inputs list stays calm.
  import type { FetchInfo, StableInfo } from '../api-types';
  import { int } from '../format';

  let {
    stable,
    fetch,
    inline = false,
    followMs = null,
  }: {
    stable?: StableInfo | null;
    fetch?: FetchInfo | null;
    inline?: boolean;
    /** The stream aligns across servers and this input has no delay of its own: its delay is the alignment minimum (milliseconds). */
    followMs?: number | null;
  } = $props();

  // Retries per minute from two samples a while apart.
  let last: { at: number; retries: number } | null = null;
  let perMin = $state<number | null>(null);
  $effect(() => {
    const retries = fetch?.retries;
    if (retries == null) return;
    const now = Date.now();
    if (last && now - last.at >= 10_000) {
      perMin = Math.max(0, Math.round(((retries - last.retries) * 60_000) / (now - last.at)));
      last = { at: now, retries };
    } else if (!last) {
      last = { at: now, retries };
    }
  });

  const activeMirror = $derived.by(() => {
    const m = fetch?.mirrors ?? [];
    if (m.length < 2) return null;
    const i = m.findIndex((x) => x.active);
    return i >= 0 ? { label: String.fromCharCode(97 + i), host: m[i].host } : null;
  });
  const mirrorsDown = $derived((fetch?.mirrors ?? []).filter((m) => !m.up).length);
  const chosen = $derived(stable && stable.sources.length > 1 ? stable.sources[stable.chosen] : null);
  const tone = $derived(
    !stable ? 'muted' : stable.state === 'holding' ? 'bad' : stable.state === 'filling' ? 'warn' : 'ok',
  );
  const title = $derived.by(() => {
    const parts: string[] = [];
    if (stable) {
      parts.push(`Delay ${(stable.delay_ms / 1000).toFixed(0)} s target, ${int(stable.underruns)} underruns, ${int(stable.skips)} skips`);
      if (stable.sources.length > 1) {
        parts.push(stable.sources.map((s, i) => `${String.fromCharCode(97 + i)}: ${s.label} (${s.alignment}, ${int(s.won)} GOPs)`).join('\n'));
        parts.push(`${int(stable.gaps)} gaps, ${int(stable.damaged)} damaged GOPs`);
      }
    }
    if (fetch) {
      parts.push(`${int(fetch.segments)} segments, ${int(fetch.segment_failures)} given up, ${int(fetch.retries)} retries, ${int(fetch.refetches)} refetches`);
      if (fetch.mirrors.length > 1) {
        parts.push(fetch.mirrors.map((m, i) => `${String.fromCharCode(97 + i)}: ${m.host} ${m.up ? 'up' : 'down'}, score ${m.score}`).join('\n'));
      }
    }
    return parts.join('\n');
  });
</script>

{#if stable || (fetch && (fetch.retries > 0 || fetch.mirrors.length > 1))}
  <svelte:element this={inline ? 'span' : 'div'} class="stable t-small" class:inline {title}>
    {#if stable}
      <span class={tone}>
        {#if stable.state === 'filling'}filling {(stable.buffer_ms / 1000).toFixed(1)} of {(stable.delay_ms / 1000).toFixed(0)} s{:else if stable.state === 'holding'}buffer empty, holding{:else}buffer {(stable.buffer_ms / 1000).toFixed(1)} s{/if}
      </span>
    {/if}
    {#if followMs != null}<span data-align="follows">· delay follows the alignment minimum ({(followMs / 1000).toFixed(0)} s)</span>{/if}
    {#if stable?.capped}<span class="warn">· bit-rate cap limits the delay</span>{/if}
    {#if fetch}
      <span>· {perMin ?? 0} retries/min</span>
      {#if activeMirror}<span>· mirror {activeMirror.label}</span>{/if}
      {#if mirrorsDown > 0}<span class="warn">· {mirrorsDown} down</span>{/if}
    {/if}
    {#if chosen}<span>· from source {String.fromCharCode(97 + (stable?.chosen ?? 0))}</span>{/if}
  </svelte:element>
{/if}

<style>
  .stable {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    padding: 2px 0 6px;
    color: var(--muted);
  }
  .inline {
    display: inline;
    padding: 0 0 0 6px;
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
</style>
