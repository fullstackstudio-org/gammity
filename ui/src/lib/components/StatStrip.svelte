<script lang="ts" module>
  export interface Figure {
    key: string;
    /** Small label above the number. */
    label: string;
    /** The big number or name. */
    value: string;
    /** Small unit after the value ("Mbit/s", "min", "62%"). */
    unit?: string;
    /** A sparkline to the right of the value; left out until it says something. */
    spark?: { values: number[]; label: string; color?: string };
    /** The muted line under the value. */
    sub: string;
    /** Colours the value when it needs a look (never the only sign: the muted line says why). */
    tone?: 'warn' | 'bad';
    /** Hover text for the whole figure. */
    title?: string;
  }
</script>

<script lang="ts">
  // A row of key figures: equal cells separated by hairlines, each with a small label, a big
  // value with a small unit, an optional sparkline and a muted line. The same look as the key
  // figures of the Overview page, for pages that have a handful of figures and no links.
  import Sparkline from './Sparkline.svelte';

  let { figures, label = 'Key figures' }: { figures: Figure[]; label?: string } = $props();

  /** A sparkline only says something with a few points that are not all zero. */
  const moving = (values: number[]) => values.length > 2 && values.some((v) => v > 0);
</script>

<section class="figures" aria-label={label}>
  {#each figures as f (f.key)}
    <div class="fig" title={f.title}>
      <span class="label">{f.label}</span>
      <span class="value num">
        <strong class={f.tone}>{f.value}</strong>{#if f.unit}<span class="unit">{f.unit}</span>{/if}
        {#if f.spark && moving(f.spark.values)}
          <span class="spark"><Sparkline values={f.spark.values} width={64} height={24} color={f.spark.color} label={f.spark.label} /></span>
        {/if}
      </span>
      <span class="sub num">{f.sub}</span>
    </div>
  {/each}
</section>

<style>
  .figures {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
  }
  .fig {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    padding: var(--s-4) var(--s-5);
    border-left: 1px solid var(--line);
  }
  .fig:first-child {
    border-left: 0;
    padding-left: 0;
  }
  .label {
    font-size: var(--t-meta);
    line-height: 18px;
    font-weight: 500;
    color: var(--ink-2);
  }
  .value {
    display: flex;
    align-items: baseline;
    gap: 5px;
    margin-top: 2px;
    min-width: 0;
    white-space: nowrap;
  }
  .value strong {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    font-size: 30px;
    line-height: 36px;
    font-weight: 600;
    letter-spacing: -0.02em;
    font-stretch: var(--w-narrow);
  }
  .value strong.warn {
    color: var(--warn);
  }
  .value strong.bad {
    color: var(--alarm);
  }
  .unit {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink-2);
  }
  .spark {
    display: inline-grid;
    margin-left: auto;
    padding-left: var(--s-2);
    align-self: center;
  }
  /* The muted line wraps instead of being cut: its words are what tell the figure apart. */
  .sub {
    overflow-wrap: anywhere;
    text-wrap: pretty;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }

  @media (max-width: 640px) {
    .figures {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .fig,
    .fig:first-child {
      padding: var(--s-3);
      border-left: 0;
      border-top: 1px solid var(--line);
    }
    .fig:nth-child(-n + 2) {
      border-top: 0;
    }
    .fig:nth-child(even) {
      border-left: 1px solid var(--line);
    }
    .fig:nth-child(odd) {
      padding-left: 0;
    }
    .value strong {
      font-size: 24px;
      line-height: 30px;
    }
    .spark {
      display: none;
    }
  }
</style>
