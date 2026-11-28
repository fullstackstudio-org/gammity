<script lang="ts">
  import type { PidRow } from '../api-types';
  import { bitrate, hex, int } from '../format';
  import { hexByte, kindColor, kindName } from '../pidkind';

  let { row, total, hasPcr }: { row: PidRow; total: number; hasPcr: boolean } = $props();

  const pesErrors = $derived(row.pes_start_errors + row.pes_length_errors);
  const share = $derived(Math.min(100, (row.bitrate_bps / Math.max(total, 1)) * 100));

  /** Microseconds as milliseconds with one decimal. */
  function ms(us: number): string {
    return `${(us / 1000).toFixed(1)} ms`;
  }
</script>

<tr>
  <td class="mono nowrap">{hex(row.pid)} <span class="muted">({row.pid})</span></td>
  <td class="type">
    <span class="nowrap"><span class="dot" style:background={kindColor[row.kind]}></span>{kindName[row.kind]}</span>
    <div class="t-small">{row.label}{row.program != null ? `, program ${row.program}` : ''}</div>
  </td>
  <td>
    {row.codec ?? '-'}
    {#if row.stream_type != null && !row.codec?.startsWith('type ')}
      <div class="t-small mono">type {hexByte(row.stream_type)}</div>
    {/if}
  </td>
  <td>{row.language ?? '-'}</td>
  <td class="r num">{row.pid === 0x1fff ? '' : bitrate(row.bitrate_bps)}</td>
  <td class="bar">
    <span class="track"><span style:width="{share}%" style:background={kindColor[row.kind]}></span></span>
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
        <span class:warn={row.pcr.interval_max_us > 40_000}>{ms(row.pcr.interval_max_us)}</span>
        <span class="muted">/ {ms(row.pcr.interval_avg_us)}</span>
        <div class="t-small">
          jitter {ms(row.pcr.jitter_us)}{#if row.pcr.discontinuities > 0}, <span class="bad">{int(row.pcr.discontinuities)} jumps</span>{/if}
        </div>
      {/if}
    </td>
  {/if}
  <td>{#if row.scrambled}<span class="warn">Yes</span>{:else}<span class="muted">No</span>{/if}</td>
</tr>

<style>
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
  .type {
    min-width: 11rem;
  }
  .nowrap,
  .pcr {
    white-space: nowrap;
  }
  .dot {
    display: inline-block;
    width: 9px;
    height: 9px;
    margin-right: 7px;
    border-radius: 50%;
  }
  .track {
    display: block;
    height: 6px;
    border-radius: 3px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .track span {
    display: block;
    height: 100%;
  }
</style>
