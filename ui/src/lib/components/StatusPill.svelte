<script lang="ts">
  // The status pill at the right of every page header: one rounded bar with the numbers of the
  // server that matter at a glance. It reads the live store, so it is as fresh as the socket.
  import { bitrateParts, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { target } from '../target.svelte';

  const sys = $derived(live.system);
  const link = $derived(
    live.conn === 'open' && !live.stale
      ? { text: 'Live', color: 'var(--onair)' }
      : live.conn === 'connecting'
        ? { text: 'Connecting', color: 'var(--caution)' }
        : { text: 'Not live', color: 'var(--alarm)' },
  );
  const inRate = $derived(bitrateParts(sys?.in_bps ?? 0));
  const outRate = $derived(bitrateParts(sys?.out_bps ?? 0));
</script>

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
    {#if sys && sys.streams_error > 0}<span class="num bad" title="Streams in error">{int(sys.streams_error)} error</span>{/if}
  </span>
  <span class="cell"><span class="k">Clients</span> <span class="num"><strong>{sys ? int(sys.sessions) : '-'}</strong></span></span>
  <span class="cell"><span class="k">In</span> <span class="num"><strong>{sys ? inRate.value : '-'}</strong> {sys ? inRate.unit : ''}</span></span>
  <span class="cell"><span class="k">Out</span> <span class="num"><strong>{sys ? outRate.value : '-'}</strong> {sys ? outRate.unit : ''}</span></span>
  <span class="cell"><span class="k">Uptime</span> <span class="num">{sys ? duration(sys.uptime_s) : '-'}</span></span>
</div>

<style>
  .pill {
    display: inline-flex;
    align-items: stretch;
    max-width: 100%;
    border: 1px solid var(--line);
    border-radius: var(--radius-card);
    background: var(--surface-2);
    font-size: 12.5px;
    font-variant-numeric: tabular-nums;
    line-height: 1.2;
    white-space: nowrap;
    overflow: hidden;
  }
  .cell {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 5px 12px;
  }
  .cell + .cell {
    border-left: 1px solid var(--line);
  }
  .cell.link {
    background: var(--surface);
  }
  .link {
    font-weight: 600;
    gap: 6px;
  }
  .k {
    color: var(--muted);
  }
  strong {
    font-weight: 600;
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  @media (max-width: 1250px) {
    .k {
      display: none;
    }
    .cell {
      padding: 5px 9px;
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
