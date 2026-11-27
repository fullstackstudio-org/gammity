<script lang="ts" module>
  export interface ChartSeries {
    key: string;
    label: string;
    color: string;
    /** One value per entry of `times`. */
    values: number[];
    /** Which vertical axis the series uses; default left. */
    axis?: 'l' | 'r';
    /** SVG dash pattern, so a second series differs by more than colour. */
    dash?: string;
    area?: boolean;
    /** Text for the legend and tooltip. */
    format: (value: number) => string;
  }
</script>

<script lang="ts">
  // A small hand-rolled time-series chart (SVG, no library): gridlines, optional second axis,
  // hover read-out. The x axis is time; `domain` fixes its start and end so a series that only
  // has a few points does not stretch over the whole width.
  import { clockShort } from '../format';

  let {
    times,
    series,
    domain,
    height = 210,
    axisFormat,
    rightAxisFormat,
    empty = 'No data points yet.',
    label,
    minTop = 1,
  }: {
    times: number[];
    series: ChartSeries[];
    domain: [number, number];
    height?: number;
    /** Tick labels of the left axis (and of the right one when `rightAxisFormat` is not set). */
    axisFormat: (value: number) => string;
    rightAxisFormat?: (value: number) => string;
    empty?: string;
    label: string;
    /** Smallest top of an axis, so a small count does not get fractional ticks. */
    minTop?: number;
  } = $props();

  let width = $state(600);
  let hover = $state<number | null>(null);

  const hasRight = $derived(series.some((s) => s.axis === 'r'));
  const padL = 46;
  const padR = $derived(hasRight ? 46 : 14);
  const padT = 8;
  const padB = 24;
  const plotW = $derived(Math.max(10, width - padL - padR));
  const plotH = $derived(height - padT - padB);

  /** A round upper bound for an axis: 1, 2, 2.5, 5 or 10 times a power of ten. */
  function niceMax(max: number): number {
    if (max <= minTop) return minTop;
    const exp = Math.pow(10, Math.floor(Math.log10(max)));
    const f = max / exp;
    const nice = f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 ? 2.5 : f <= 5 ? 5 : 10;
    return nice * exp;
  }

  function topOf(axis: 'l' | 'r'): number {
    let max = 0;
    for (const s of series) {
      if ((s.axis ?? 'l') !== axis) continue;
      for (const v of s.values) if (v > max) max = v;
    }
    return niceMax(max);
  }
  const topL = $derived(topOf('l'));
  const topR = $derived(topOf('r'));

  const x = (t: number) => padL + ((t - domain[0]) / Math.max(1, domain[1] - domain[0])) * plotW;
  const y = (v: number, top: number) => padT + plotH - Math.min(v / top, 1) * plotH;

  const grid = [0, 0.25, 0.5, 0.75, 1];

  const xTicks = $derived.by(() => {
    const span = domain[1] - domain[0];
    const step = span > 30 * 60_000 ? 10 * 60_000 : span > 10 * 60_000 ? 5 * 60_000 : 60_000;
    const first = Math.ceil(domain[0] / step) * step;
    const out: number[] = [];
    for (let t = first; t <= domain[1]; t += step) out.push(t);
    return out;
  });

  function path(s: ChartSeries): { line: string; area: string } | null {
    if (times.length < 2) return null;
    const top = (s.axis ?? 'l') === 'l' ? topL : topR;
    const pts = times.map((t, i) => `${x(t).toFixed(1)},${y(s.values[i] ?? 0, top).toFixed(1)}`);
    const base = padT + plotH;
    return {
      line: `M${pts.join('L')}`,
      area: `M${x(times[0]).toFixed(1)},${base}L${pts.join('L')}L${x(times[times.length - 1]).toFixed(1)},${base}Z`,
    };
  }

  function onMove(event: PointerEvent) {
    const rect = (event.currentTarget as SVGElement).getBoundingClientRect();
    const px = event.clientX - rect.left;
    let best = 0;
    let bestDist = Infinity;
    times.forEach((t, i) => {
      const d = Math.abs(x(t) - px);
      if (d < bestDist) {
        best = i;
        bestDist = d;
      }
    });
    hover = best;
  }

  const hoverX = $derived(hover !== null && times[hover] !== undefined ? x(times[hover]) : 0);
  const tipLeft = $derived(hoverX > width * 0.6);
</script>

<div class="chart" bind:clientWidth={width}>
  <ul class="legend">
    {#each series as s (s.key)}
      <li>
        <svg width="22" height="8" aria-hidden="true">
          <line x1="1" y1="4" x2="21" y2="4" stroke={s.color} stroke-width="2.5" stroke-dasharray={s.dash} stroke-linecap="round" />
        </svg>
        <span>{s.label}</span>
        {#if times.length > 0}<strong class="num">{s.format(s.values[hover ?? times.length - 1] ?? 0)}</strong>{/if}
      </li>
    {/each}
  </ul>

  {#if times.length < 2}
    <div class="empty" style:height="{height}px">{empty}</div>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <svg
      {width}
      {height}
      viewBox="0 0 {width} {height}"
      role="img"
      aria-label={label}
      onpointermove={onMove}
      onpointerleave={() => (hover = null)}
    >
      {#each grid as g (g)}
        {@const gy = padT + plotH - g * plotH}
        <line x1={padL} x2={padL + plotW} y1={gy} y2={gy} stroke="var(--line)" stroke-width="1" />
        <text x={padL - 8} y={gy + 4} text-anchor="end" class="tick">{axisFormat(g * topL)}</text>
        {#if hasRight}
          <text x={padL + plotW + 8} y={gy + 4} text-anchor="start" class="tick">{(rightAxisFormat ?? axisFormat)(g * topR)}</text>
        {/if}
      {/each}
      {#each xTicks as t (t)}
        <text x={x(t)} y={height - 6} text-anchor="middle" class="tick">{clockShort(t)}</text>
      {/each}

      {#each series as s (s.key)}
        {@const p = path(s)}
        {#if p}
          {#if s.area}<path d={p.area} fill={s.color} opacity="0.1" />{/if}
          <path d={p.line} fill="none" stroke={s.color} stroke-width="2" stroke-dasharray={s.dash} stroke-linejoin="round" stroke-linecap="round" />
        {/if}
      {/each}

      {#if hover !== null && times[hover] !== undefined}
        <line x1={hoverX} x2={hoverX} y1={padT} y2={padT + plotH} stroke="var(--muted)" stroke-width="1" stroke-dasharray="3 3" />
        {#each series as s (s.key)}
          <circle cx={hoverX} cy={y(s.values[hover] ?? 0, (s.axis ?? 'l') === 'l' ? topL : topR)} r="3.5" fill="var(--surface)" stroke={s.color} stroke-width="2" />
        {/each}
      {/if}
    </svg>
    {#if hover !== null && times[hover] !== undefined}
      <div class="tip" style:left={tipLeft ? 'auto' : `${hoverX + 12}px`} style:right={tipLeft ? `${width - hoverX + 12}px` : 'auto'}>
        <div class="when num">{clockShort(times[hover])}</div>
        {#each series as s (s.key)}
          <div class="num"><span style:color={s.color}>{s.label}</span> {s.format(s.values[hover] ?? 0)}</div>
        {/each}
      </div>
    {/if}
  {/if}
</div>

<style>
  .chart {
    position: relative;
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 18px;
    margin: 0 0 6px;
    padding: 0;
    list-style: none;
    font-size: 13.5px;
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }
  .legend strong {
    font-weight: 600;
  }
  svg {
    display: block;
    touch-action: none;
  }
  .tick {
    font-size: 12px;
    fill: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .empty {
    display: grid;
    place-items: center;
    border: 1px dashed var(--line);
    border-radius: 6px;
    color: var(--muted);
    font-size: 14px;
    text-align: center;
    padding: 0 16px;
  }
  .tip {
    position: absolute;
    top: 30px;
    pointer-events: none;
    padding: 6px 10px;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 6px;
    box-shadow: var(--shadow-pop);
    font-size: 13px;
    white-space: nowrap;
    z-index: 2;
  }
  .when {
    color: var(--muted);
    margin-bottom: 2px;
  }
</style>
