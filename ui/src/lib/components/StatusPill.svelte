<script lang="ts">
  // Two uses of the one pill shape.
  //  - Without `state`: the status bar at the right of every page header, one rounded bar with the
  //    numbers of the server that matter at a glance. It reads the live store, so it is as fresh
  //    as the socket.
  //  - With `state`: a lamp, a word and optionally "since" in one pill, for headers, cards and rows
  //    ("On air for 2 h 14 min"). `size` is "sm" (rows) or "md" (headers).
  import { duration, int } from '../format';
  import { live } from '../live.svelte';
  import { target } from '../target.svelte';
  import StatusMark, { type MarkState } from './StatusMark.svelte';

  let {
    state: lamp,
    since,
    size = 'md',
  }: { state?: MarkState; since?: string; size?: 'sm' | 'md' } = $props();

  const sys = $derived(live.system);
  // Link state: green while the socket is live, amber while it (re)connects or went quiet, grey
  // when it is closed.
  const link = $derived.by((): { text: string; color: string } => {
    if (live.conn === 'open') {
      return live.stale ? { text: 'Stalled', color: 'var(--warn)' } : { text: 'Live', color: 'var(--onair)' };
    }
    if (live.conn === 'connecting') {
      return { text: live.lastMessageAt > 0 ? 'Reconnecting' : 'Connecting', color: 'var(--warn)' };
    }
    return { text: 'Offline', color: 'var(--ink-3)' };
  });

  /** A bit rate as a whole number (at most three digits) and a unit, so the figure keeps its width. */
  function rate(bps: number): { value: string; unit: string } {
    const units = ['bit/s', 'kbit/s', 'Mbit/s', 'Gbit/s', 'Tbit/s'];
    let v = Math.max(0, bps);
    let i = 0;
    while (v >= 999.5 && i < units.length - 1) {
      v /= 1000;
      i += 1;
    }
    return { value: Math.round(v).toString(), unit: units[i] };
  }

  // `system.stats.in_bps` is the sum of the active inputs of all streams, DVB included. The DVB
  // part is the same sum over the streams whose active input is a `dvb` input, so the network
  // figure is the rest.
  const dvbBps = $derived(
    live.streams.reduce((n, r) => (r.active_input?.kind === 'dvb' ? n + r.input_bitrate_bps : n), 0),
  );
  const netBps = $derived(Math.max(0, (sys?.in_bps ?? 0) - dvbBps));
  const net = $derived(rate(netBps));
  const dvb = $derived(rate(dvbBps));
  const out = $derived(rate(sys?.out_bps ?? 0));
  const offAir = $derived(sys?.streams_error ?? 0);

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
  <div class="bar" role="status" aria-label="Live numbers" title={target.remote ? `Live data of ${target.name}` : undefined}>
    <!-- The version of the server; while the connection is not live, its state takes the place. -->
    <div class="item state" style:--c={link.color} title={link.text === 'Live' ? 'Connected: the numbers are live' : `Connection: ${link.text}`}>
      <span class="k">Version</span>
      {#if link.text === 'Live'}
        <span class="v">{live.serverVersion ? `v${live.serverVersion}` : '-'}<span class="sr-only"> Live</span></span>
      {:else}
        <span class="v warn"><i class="dot" class:ring={link.text !== 'Offline'} aria-hidden="true"></i>{link.text}</span>
      {/if}
    </div>
    <div class="item streams" title={offAir > 0 ? `${int(offAir)} streams off air` : 'Streams on air / configured'}>
      <span class="k">Streams</span>
      <span class="v num" class:bad={offAir > 0}>{sys ? `${int(sys.streams_onair)} / ${int(sys.streams_total)}` : '-'}</span>
    </div>
    <div class="item clients">
      <span class="k">Clients</span>
      <span class="v num">{sys ? int(sys.sessions) : '-'}</span>
    </div>
    <div class="item rate" title={dvbBps > 0 ? 'Network input, without the DVB adapters' : 'Network input'}>
      <span class="k">In</span>
      <span class="v num"><span class="n">{sys ? net.value : '-'}</span> <span class="u">{sys ? net.unit : ''}</span></span>
    </div>
    {#if dvbBps > 0}
      <div class="item rate" title="Input from DVB adapters, counted apart from the network input">
        <span class="k">DVB</span>
        <span class="v num"><span class="n">{dvb.value}</span> <span class="u">{dvb.unit}</span></span>
      </div>
    {/if}
    <div class="item rate out">
      <span class="k">Out</span>
      <span class="v num"><span class="n">{sys ? out.value : '-'}</span> <span class="u">{sys ? out.unit : ''}</span></span>
    </div>
    <div class="item uptime">
      <span class="k">Uptime</span>
      <span class="v num">{sys ? duration(sys.uptime_s) : '-'}</span>
    </div>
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

  /* Equal columns: every item is as wide as the widest, so the bar reads as one even row. */
  .bar {
    display: inline-grid;
    grid-auto-flow: column;
    grid-auto-columns: minmax(6.5rem, 1fr);
    align-items: stretch;
    max-width: 100%;
    font-size: var(--t-meta);
    font-variant-numeric: tabular-nums;
    line-height: 16px;
    white-space: nowrap;
    overflow: hidden;
  }
  .item {
    display: flex;
    flex-direction: column;
    gap: 1px;
    padding: 0 14px;
    border-left: 1px solid var(--line);
  }
  .item:first-child {
    padding-left: 0;
    border-left: 0;
  }
  .item:last-child {
    padding-right: 0;
  }
  /* The version opens the bar; its label and value sit right, against the first hairline. */
  .item.state {
    align-items: flex-end;
    text-align: right;
  }
  .k {
    color: var(--ink-3);
    font-size: var(--t-small);
  }
  .v {
    color: var(--ink);
    font-size: var(--t-body);
    font-weight: 500;
  }
  /* Fixed slots: the width of a figure does not depend on its value. */
  .state .v.warn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--c);
  }
  .dot {
    flex: none;
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--c);
  }
  .dot.ring {
    background: transparent;
    box-shadow: inset 0 0 0 2px var(--c);
  }
  .streams .v {
    min-width: 7.5ch;
  }
  .clients .v {
    min-width: 4ch;
  }
  .rate .v {
    display: inline-flex;
    align-items: baseline;
    gap: 4px;
  }
  /* The number starts under its label; the item keeps its width through the min-width of .v. */
  .rate .n {
    font-variant-numeric: tabular-nums;
  }
  .rate .u {
    color: var(--ink-3);
    font-size: var(--t-meta);
    font-weight: 400;
  }
  .uptime .v {
    min-width: 12ch;
  }
  .bad {
    color: var(--alarm);
  }
  /* Narrow: the less important items go first. */
  @media (max-width: 1280px) {
    .uptime {
      display: none;
    }
  }
  @media (max-width: 1100px) {
    .clients {
      display: none;
    }
  }
  @media (max-width: 900px) {
    .out {
      display: none;
    }
  }
  @media (max-width: 700px) {
    .item {
      padding: 0 10px;
    }
    .rate:not(.out) {
      display: none;
    }
  }
  @media (max-width: 480px) {
    .item:not(.state) {
      display: none;
    }
  }
</style>
