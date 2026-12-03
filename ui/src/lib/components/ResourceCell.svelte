<script lang="ts">
  // One resource (CPU, memory, disk, GPU sessions, video memory, load) as a fixed four-row cell:
  // label, the value line, a short bar and one muted detail line. Every row has the same height in
  // every cell, so cells next to each other line up. The bar turns warn from 80 % and bad from 90 %.
  import type { Snippet } from 'svelte';
  import Meter from './Meter.svelte';

  let {
    label,
    value,
    hint,
    fraction = null,
    meterLabel,
    detail = '',
    title,
    side,
  }: {
    label: string;
    /** The value line: the big number, or "0 of 16". */
    value: string;
    /** Muted text inline after the value ("probed"), never on its own line. */
    hint?: string;
    /** 0 to 1; null leaves the bar as an empty track. */
    fraction?: number | null;
    meterLabel: string;
    /** The one muted detail line (truncated; the full text is the tooltip). */
    detail?: string;
    title?: string;
    /** Right of the value line (a sparkline). */
    side?: Snippet;
  } = $props();

  const tone = $derived(fraction != null && fraction >= 0.9 ? 'bad' : fraction != null && fraction >= 0.8 ? 'warn' : 'ok');
</script>

<div class="cell" {title}>
  <span class="label">{label}</span>
  <span class="valueline">
    <span class="value num">{value}</span>{#if hint}<span class="hint">{hint}</span>{/if}
    {#if side}<span class="side">{@render side()}</span>{/if}
  </span>
  <Meter block {fraction} text="" label={meterLabel} {tone} />
  <span class="detail num" title={detail || undefined}>{detail || ' '}</span>
</div>

<style>
  .cell {
    display: grid;
    grid-template-rows: 18px 30px 6px 18px;
    row-gap: var(--s-2);
    align-content: start;
    min-width: 0;
  }
  .label {
    font-size: var(--t-meta);
    line-height: 18px;
    font-weight: 500;
    color: var(--ink-2);
  }
  .valueline {
    display: flex;
    align-items: baseline;
    gap: var(--s-2);
    min-width: 0;
    white-space: nowrap;
  }
  .value {
    font-size: 22px;
    line-height: 30px;
    font-weight: 600;
    letter-spacing: -0.01em;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .hint {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .side {
    margin-left: auto;
    align-self: center;
    display: inline-grid;
  }
  .detail {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
</style>
