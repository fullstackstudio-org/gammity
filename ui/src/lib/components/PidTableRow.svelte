<script lang="ts">
  import type { PidRow } from '../api-types';
  import { bitrate, hex, int } from '../format';
  import { hexByte, kindColor, kindName } from '../pidkind';

  let { row, total, hasPcr, variant }: { row: PidRow; total: number; hasPcr: boolean; variant: 'live' | 'probe' } = $props();

  const live = $derived(variant === 'live');
  const pesErrors = $derived(row.pes_start_errors + row.pes_length_errors);
  const share = $derived(Math.min(100, (row.bitrate_bps / Math.max(total, 1)) * 100));
  /** Media tracks stand out; tables, null packets and unknown PIDs are quieter. */
  const media = $derived(row.kind === 'video' || row.kind === 'audio' || row.kind === 'subtitle' || row.kind === 'teletext');
  // A null packet's dot would vanish on the hairline colour.
  const color = $derived(row.kind === 'null' ? 'var(--ink-3)' : kindColor[row.kind]);
  const codec = $derived(row.codec && !row.codec.startsWith('type ') ? row.codec : null);
  /** What the PID carries: the PMT's own words, the codec when the label does not say it. */
  const what = $derived(row.label || codec || '');
  const codecExtra = $derived(codec && !what.toLowerCase().includes(codec.toLowerCase()) ? codec : null);
  const codecTitle = $derived(row.stream_type != null ? `Stream type ${hexByte(row.stream_type)}` : undefined);

  /** Microseconds as milliseconds with one decimal. */
  function ms(us: number): string {
    return `${(us / 1000).toFixed(1)} ms`;
  }
</script>

<tr class:quiet={!media}>
  <td class="pid nowrap"><span class="num dec">{row.pid}</span> <span class="mono hexa">{hex(row.pid)}</span></td>
  <td class="nowrap"><span class="kind"><span class="dot" style:background={color}></span>{kindName[row.kind]}</span></td>
  <td class="desc" title={codecTitle}>
    <span>{what}</span>
    {#if codecExtra}<span class="sub">{codecExtra}</span>{/if}
    {#if row.language}<span class="sub">{row.language}</span>{/if}
  </td>
  <td class="r num nowrap">{row.pid === 0x1fff ? '' : bitrate(row.bitrate_bps)}</td>
  {#if live}
    <td class="share"><span class="track"><span style:width="{share}%" style:background={color}></span></span></td>
  {/if}
  <td class="r num" class:bad={row.cc_errors > 0} class:zero={row.cc_errors === 0}>{int(row.cc_errors)}</td>
  {#if live}
    <td class="r num" class:bad={pesErrors > 0} class:zero={pesErrors === 0} title="{int(row.pes_start_errors)} start code, {int(row.pes_length_errors)} length">{int(pesErrors)}</td>
  {/if}
  {#if hasPcr}
    <td class="pcr num nowrap">
      {#if row.pcr}
        <span class:warn={row.pcr.interval_max_us > 40_000} title="Longest PCR interval / average">{ms(row.pcr.interval_max_us)} <span class="sub">/ {ms(row.pcr.interval_avg_us)}</span></span>
        <span class="sub">jitter {ms(row.pcr.jitter_us)}</span>
        {#if row.pcr.discontinuities > 0}<span class="bad">{int(row.pcr.discontinuities)} jumps</span>{/if}
      {/if}
    </td>
  {/if}
  <td class="nowrap">{#if row.scrambled}<span class="warn">Scrambled</span>{/if}</td>
</tr>

<style>
  td {
    padding: 10px var(--s-3);
    border-bottom: 1px solid var(--line);
    vertical-align: middle;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  td:first-child {
    padding-left: 0;
  }
  tr:last-child td {
    border-bottom: 0;
  }
  .quiet td {
    color: var(--ink-2);
  }
  .r {
    text-align: right;
  }
  .nowrap {
    white-space: nowrap;
  }
  .dec {
    font-weight: 600;
    color: var(--ink);
  }
  .quiet .dec {
    font-weight: 500;
    color: var(--ink-2);
  }
  .hexa,
  .sub {
    color: var(--ink-3);
  }
  .desc {
    white-space: nowrap;
  }
  .desc .sub {
    margin-left: var(--s-2);
  }
  .kind {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex: none;
  }
  .zero {
    color: var(--ink-3);
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .warn {
    color: var(--warn);
    font-weight: 600;
  }
  .pcr .sub {
    margin-left: 6px;
  }
  .track {
    display: block;
    height: 4px;
    border-radius: 2px;
    background: var(--line);
    overflow: hidden;
  }
  .track span {
    display: block;
    height: 100%;
    opacity: 0.8;
  }
</style>
