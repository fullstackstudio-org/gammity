<script lang="ts">
  // Two uses of the one pill shape.
  //  - Without `state`: the status bar at the right of every page header, one rounded bar with the
  //    numbers of the server that matter at a glance. It reads the live store, so it is as fresh
  //    as the socket.
  //  - With `state`: a lamp, a word and optionally "since" in one pill, for headers, cards and rows
  //    ("On air for 2 h 14 min"). `size` is "sm" (rows) or "md" (headers).
  import { bitrateParts, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { target } from '../target.svelte';
  import StatusMark, { type MarkState } from './StatusMark.svelte';

  let {
    state: lamp,
    since,
    size = 'md',
  }: { state?: MarkState; since?: string; size?: 'sm' | 'md' } = $props();

  const sys = $derived(live.system);
  const link = $derived(
    live.conn === 'open' && !live.stale
      ? { text: 'Live', color: 'var(--onair)' }
      : live.conn === 'connecting'
        ? { text: 'Connecting', color: 'var(--warn)' }
        : { text: 'Not live', color: 'var(--alarm)' },
  );
  const inRate = $derived(bitrateParts(sys?.in_bps ?? 0));
  const outRate = $derived(bitrateParts(sys?.out_bps ?? 0));

  const tints: Record<MarkState, string> = {
    onair: 'var(--onair-tint)',
    degraded: 'var(--warn-tint)',
    starting: 'var(--wait-tint)',
    idle: 'var(--wait-tint)',
    error: 'var(--alarm-tint)',
    off: 'var(--off-tint)',
  };
</script>

{#if lamp}
  <span class="lamp {size}" style:background={tints[lamp]}>
    <StatusMark status={lamp} />
    {#if since}<span class="since num">{since}</span>{/if}
  </span>
{:else}
  <div class="pill" role="status" aria-label="Live numbers" title={target.remote ? `Live data of ${target.name}` : undefined}>
    <span class="cell link" style:color={link.color}>
      <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true">
        {#if link.text === 'Live'}
          <circle cx="5" cy="5" r="4.5" fill="currentColor" />
        {:else if link.text === 'Connecting'}
          <circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.8" />
        {:else}
          <rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" />
        {/if}
      </svg>
      {link.text}
    </span>
    {#if live.serverVersion}
      <span class="cell"><span class="k">Version</span> <span class="num">v{live.serverVersion}</span></span>
    {/if}
    <span class="cell">
      <span class="k">Streams</span>
      <span class="num"><strong>{sys ? int(sys.streams_onair) : '-'}</strong>{sys ? ` / ${int(sys.streams_total)}` : ''}</span>
      {#if sys && sys.streams_error > 0}<span class="num bad" title="Streams off air">{int(sys.streams_error)} off air</span>{/if}
    </span>
    <span class="cell"><span class="k">Clients</span> <span class="num"><strong>{sys ? int(sys.sessions) : '-'}</strong></span></span>
    <span class="cell"><span class="k">In</span> <span class="num"><strong>{sys ? inRate.value : '-'}</strong> {sys ? inRate.unit : ''}</span></span>
    <span class="cell"><span class="k">Out</span> <span class="num"><strong>{sys ? outRate.value : '-'}</strong> {sys ? outRate.unit : ''}</span></span>
    <span class="cell"><span class="k">Uptime</span> <span class="num">{sys ? duration(sys.uptime_s) : '-'}</span></span>
  </div>
{/if}

<style>
  .lamp {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    border-radius: var(--r-pill);
    white-space: nowrap;
  }
  .lamp.md {
    padding: 3px 12px 3px 10px;
    font-size: var(--t-body);
  }
  .lamp.sm {
    padding: 1px 9px 1px 8px;
    font-size: var(--t-meta);
  }
  .since {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }

  .pill {
    display: inline-flex;
    align-items: center;
    gap: 14px;
    max-width: 100%;
    padding: 4px 14px;
    border: 1px solid var(--line);
    border-radius: var(--r-pill);
    background: var(--paper);
    font-size: var(--t-meta);
    font-variant-numeric: tabular-nums;
    line-height: 18px;
    white-space: nowrap;
    overflow: hidden;
  }
  .cell {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .link {
    font-weight: 600;
    gap: 6px;
  }
  .k {
    color: var(--ink-3);
  }
  strong {
    font-weight: 600;
    color: var(--ink);
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  @media (max-width: 1250px) {
    .k {
      display: none;
    }
    .pill {
      gap: 10px;
    }
  }
  @media (max-width: 900px) {
    .cell:nth-child(2),
    .cell:nth-child(6),
    .cell:nth-child(7) {
      display: none;
    }
  }
  @media (max-width: 560px) {
    .pill {
      display: none;
    }
  }
</style>
