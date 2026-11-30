<script lang="ts">
  // The fill of a multiplex: its constant bitrate as one bar, split in service packets (payload),
  // tables (SI and EIT) and null packets (what is left). The numbers sit next to the bar, so the
  // split never depends on colour: payload is solid, tables are hatched, null is empty.
  import { bitrate } from '../format';

  let {
    payload,
    si,
    eit,
    nulls,
    target,
    legend = false,
    height = 10,
  }: {
    /** Bits per second of service packets. */
    payload: number;
    /** Bits per second of PAT, PMT, SDT, NIT, TDT and TOT packets. */
    si: number;
    /** Bits per second of EIT packets. */
    eit: number;
    /** Bits per second of null packets. */
    nulls: number;
    /** The configured constant bitrate. */
    target: number;
    /** Spell the three parts out under the bar. */
    legend?: boolean;
    height?: number;
  } = $props();

  const tables = $derived(si + eit);
  const sum = $derived(payload + tables + nulls);
  const share = (v: number) => (sum > 0 ? (v / sum) * 100 : 0);
  const pct = (v: number) => `${share(v).toFixed(share(v) >= 10 ? 0 : 1)}%`;
  const label = $derived(
    `Payload ${bitrate(payload)}, tables ${bitrate(tables)}, null packets ${bitrate(nulls)} of ${bitrate(target)}`,
  );
</script>

<div class="fill">
  <div class="bar" role="img" aria-label={label} style:height="{height}px">
    <span class="part payload" style:width="{share(payload)}%"></span>
    <span class="part tables" style:width="{share(tables)}%"></span>
  </div>
  {#if legend}
    <dl class="legend num">
      <div><dt><i class="key payload"></i>Payload</dt><dd>{bitrate(payload)} <span class="t-small">{pct(payload)}</span></dd></div>
      <div><dt><i class="key tables"></i>Tables (SI, EIT)</dt><dd>{bitrate(tables)} <span class="t-small">{pct(tables)}</span></dd></div>
      <div><dt><i class="key nulls"></i>Null packets</dt><dd>{bitrate(nulls)} <span class="t-small">{pct(nulls)}</span></dd></div>
    </dl>
  {/if}
</div>

<style>
  .fill {
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-width: 0;
  }
  .bar {
    display: flex;
    overflow: hidden;
    border: 1px solid var(--line);
    border-radius: 3px;
    background: var(--surface-2);
  }
  .part {
    display: block;
    height: 100%;
    min-width: 0;
    transition: width 0.4s ease;
  }
  .payload {
    background: var(--accent);
  }
  .tables {
    background: repeating-linear-gradient(135deg, var(--series2) 0 2px, transparent 2px 4px);
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 22px;
    margin: 0;
    font-size: 13.5px;
  }
  .legend > div {
    display: flex;
    align-items: baseline;
    gap: 8px;
  }
  .legend dt {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--muted);
  }
  .legend dd {
    margin: 0;
    font-weight: 600;
  }
  .key {
    display: inline-block;
    width: 12px;
    height: 10px;
    border: 1px solid var(--line);
    border-radius: 2px;
  }
  .key.payload {
    background: var(--accent);
    border-color: var(--accent);
  }
  .key.tables {
    background: repeating-linear-gradient(135deg, var(--series2) 0 2px, transparent 2px 4px);
  }
  .key.nulls {
    background: var(--surface-2);
  }
  @media (prefers-reduced-motion: reduce) {
    .part {
      transition: none;
    }
  }
</style>
