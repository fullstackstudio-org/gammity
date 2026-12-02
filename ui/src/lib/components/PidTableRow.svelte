<script lang="ts">
  import type { PidRow } from '../api-types';
  import { bitrate, hex, int } from '../format';
  import { hexByte, kindName } from '../pidkind';

  let { row, total, hasPcr }: { row: PidRow; total: number; hasPcr: boolean } = $props();

  const pesErrors = $derived(row.pes_start_errors + row.pes_length_errors);
  const share = $derived(Math.min(100, (row.bitrate_bps / Math.max(total, 1)) * 100));
  /** Media tracks stand out; tables, null packets and unknown PIDs are quieter. */
  const media = $derived(row.kind === 'video' || row.kind === 'audio' || row.kind === 'subtitle' || row.kind === 'teletext');
  const chip = $derived(row.kind === 'video' ? 'video' : row.kind === 'audio' ? 'audio' : 'data');
  const codecTitle = $derived(row.stream_type != null ? `Stream type ${hexByte(row.stream_type)}` : undefined);

  /** Microseconds as milliseconds with one decimal. */
  function ms(us: number): string {
    return `${(us / 1000).toFixed(1)} ms`;
  }
</script>

<tr class:quiet={!media}>
  <td class="pid nowrap"><span class="num dec">{row.pid}</span> <span class="mono muted">{hex(row.pid)}</span></td>
  <td class="type nowrap">
    <span class="kchip {chip}">{kindName[row.kind]}</span>
    {#if !media && row.label}<span class="muted lbl">{row.label}</span>{/if}
  </td>
  <td class="nowrap" title={codecTitle}>{row.codec && !row.codec.startsWith('type ') ? row.codec : media ? (row.codec ?? '-') : ''}</td>
  <td>{row.language ?? ''}</td>
  <td class="r num nowrap">{row.pid === 0x1fff ? '' : bitrate(row.bitrate_bps)}</td>
  <td class="bar">
    <span class="track"><span class={chip} style:width="{share}%"></span></span>
  </td>
  <td class="r num" class:bad={row.cc_errors > 0} class:muted={row.cc_errors === 0}>{int(row.cc_errors)}</td>
  <td
    class="r num"
    class:bad={pesErrors > 0}
    class:muted={pesErrors === 0}
    title="{int(row.pes_start_errors)} start code, {int(row.pes_length_errors)} length"
  >{int(pesErrors)}</td>
  {#if hasPcr}
    <td class="pcr num">
      {#if row.pcr}
        <span class:warn={row.pcr.interval_max_us > 40_000} title="Longest PCR interval / average">{ms(row.pcr.interval_max_us)} <span class="muted">/ {ms(row.pcr.interval_avg_us)}</span></span>
        <span class="muted">· jitter {ms(row.pcr.jitter_us)}</span>
        {#if row.pcr.discontinuities > 0}<span class="bad"> · {int(row.pcr.discontinuities)} jumps</span>{/if}
      {/if}
    </td>
  {/if}
  <td>{#if row.scrambled}<span class="warn">Scrambled</span>{/if}</td>
</tr>

<style>
  td {
    padding-top: 14px !important;
    padding-bottom: 14px !important;
    vertical-align: middle;
  }
  .quiet td {
    color: var(--ink-2);
  }
  .dec {
    font-weight: 600;
    color: var(--ink);
  }
  .quiet .dec {
    font-weight: 500;
    color: var(--ink-2);
  }
  .muted {
    color: var(--muted);
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .warn {
    color: var(--caution);
    font-weight: 600;
  }
  .nowrap,
  .pcr {
    white-space: nowrap;
  }
  .lbl {
    margin-left: 8px;
  }
  .kchip {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    height: 22px;
    min-width: 64px;
    padding: 0 10px;
    border-radius: 999px;
    font-size: var(--t-small);
    font-weight: 600;
    line-height: 1;
  }
  .kchip.video {
    background: #e6effa;
    color: #1f4f8a;
  }
  .kchip.audio {
    background: #e7f4ec;
    color: #1d6b40;
  }
  .kchip.data {
    background: var(--sunk, #f2f4f7);
    color: var(--ink, #111);
  }
  .track {
    display: block;
    height: 6px;
    border-radius: 3px;
    background: var(--surface-2);
    overflow: hidden;
  }
  .track span {
    display: block;
    height: 100%;
  }
  .track .video {
    background: #3b6fb6;
  }
  .track .audio {
    background: #2f8a57;
  }
  .track .data {
    background: #9aa3ad;
  }
</style>
