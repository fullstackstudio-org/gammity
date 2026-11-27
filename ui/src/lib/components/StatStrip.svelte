<script lang="ts">
  // The segmented stat strip of the page header: version, streams, viewers, in, out, uptime.
  // Numbers in cobalt, labels in ink; the strip also says whether the numbers are live.
  import { live } from '../live.svelte';
  import { bitrateParts, int, uptime } from '../format';

  const sys = $derived(live.system);
  const link = $derived(
    live.conn === 'open' && !live.stale
      ? { text: 'Live', shape: 'dot' as const, color: 'var(--onair)' }
      : live.conn === 'connecting'
        ? { text: 'Connecting', shape: 'ring' as const, color: 'var(--caution)' }
        : { text: 'Not live', shape: 'square' as const, color: 'var(--alarm)' },
  );
  const inRate = $derived(bitrateParts(sys?.in_bps ?? 0));
  const outRate = $derived(bitrateParts(sys?.out_bps ?? 0));
  const rateText = (p: { value: string; unit: string }) => `${p.value} ${p.unit}`;
</script>

<div class="strip" class:stale={live.stale} aria-label="Server status">
  <div class="cell" role="status">
    <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
      {#if link.shape === 'dot'}
        <circle cx="5" cy="5" r="4.5" fill={link.color} />
      {:else if link.shape === 'ring'}
        <circle cx="5" cy="5" r="3.6" fill="none" stroke={link.color} stroke-width="1.8" />
      {:else}
        <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={link.color} />
      {/if}
    </svg>
    <span style:color={link.color} class="word">{link.text}</span>
    {#if live.serverVersion}<span class="ver">v{live.serverVersion}</span>{/if}
  </div>
  <div class="cell" title="Streams online out of all streams">
    <span class="lbl">Streams</span>
    <span class="val num">{sys ? `${sys.streams_onair}/${sys.streams_total}` : '-'}</span>
    {#if sys && sys.streams_error > 0}
      <span class="err num" title="Streams with an error">{sys.streams_error} error</span>
    {/if}
  </div>
  <div class="cell">
    <span class="lbl">Viewers</span>
    <span class="val num">{sys ? int(sys.sessions) : '-'}</span>
  </div>
  <div class="cell" title="Inbound bandwidth: the sum of the active inputs">
    <span class="lbl">In</span>
    <span class="val num">{sys ? rateText(inRate) : '-'}</span>
  </div>
  <div class="cell" title="Outbound bandwidth to viewers and destinations">
    <span class="lbl">Out</span>
    <span class="val num">{sys ? rateText(outRate) : '-'}</span>
  </div>
  <div class="cell">
    <span class="lbl">Uptime</span>
    <span class="val num">{sys ? uptime(sys.uptime_s) : '-'}</span>
  </div>
</div>

<style>
  .strip {
    display: inline-flex;
    align-items: stretch;
    max-width: 100%;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--surface);
    overflow: hidden;
    font-size: 14px;
  }
  .strip.stale {
    opacity: 0.75;
  }
  .cell {
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 7px 14px;
    white-space: nowrap;
  }
  .cell + .cell {
    border-left: 1px solid var(--line);
  }
  .lbl {
    color: var(--ink);
  }
  .val {
    color: var(--cobalt);
    font-weight: 600;
  }
  .word {
    font-weight: 600;
  }
  .ver {
    color: var(--muted);
  }
  .err {
    color: var(--alarm);
    font-weight: 600;
    font-size: 13px;
  }
</style>
