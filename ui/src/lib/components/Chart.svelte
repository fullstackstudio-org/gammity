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

  /** How one vertical axis reads its values: plain counts, or bit rates with an automatic unit. */
  export interface AxisSpec {
    kind: 'count' | 'rate';
    /** Rate axes only: bits per second per unit of the series values (1000 when they are kbit/s). */
    perUnit?: number;
    /** Smallest top of the axis (in the unit shown), so a small number does not get a cramped scale. */
    minTop?: number;
  }

  export interface AxisScale {
    ticks: { value: number; label: string }[];
    top: number;
    /** Unit caption above the axis; empty for counts. */
    unit: string;
  }

  const RATE_UNITS = [
    { div: 1, name: 'bit/s' },
    { div: 1e3, name: 'kbit/s' },
    { div: 1e6, name: 'Mbit/s' },
    { div: 1e9, name: 'Gbit/s' },
  ];

  /** The step of a tick scale: 1, 2, 2.5 or 5 times a power of ten (no 2.5 for whole numbers). */
  export function niceStep(max: number, intervals: number, whole: boolean): number {
    const raw = max / intervals;
    if (!(raw > 0)) return 1;
    const exp = Math.pow(10, Math.floor(Math.log10(raw)));
    const f = raw / exp;
    const nice = f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 && !whole ? 2.5 : f <= 5 ? 5 : 10;
    const step = nice * exp;
    return whole ? Math.max(1, step) : step;
  }

  function decimalsOf(step: number): number {
    const text = String(Number(step.toFixed(6)));
    const dot = text.indexOf('.');
    return dot < 0 ? 0 : text.length - dot - 1;
  }

  /** Nice rounded ticks for the highest value `max` (raw series units). */
  export function axisScale(max: number, spec: AxisSpec, intervals?: number): AxisScale {
    let div = 1;
    let unit = '';
    if (spec.kind === 'rate') {
      const bps = max * (spec.perUnit ?? 1);
      let pick = RATE_UNITS[1];
      for (const u of RATE_UNITS) if (bps >= u.div) pick = u;
      div = pick.div / (spec.perUnit ?? 1);
      unit = pick.name;
    }
    const scaledMax = Math.max(max / div, spec.minTop ?? 1);
    const whole = spec.kind === 'count';
    const step = niceStep(scaledMax, intervals ?? 4, whole);
    const n = intervals ?? Math.max(1, Math.ceil(scaledMax / step - 1e-9));
    const digits = decimalsOf(step);
    const fmt = new Intl.NumberFormat('en-GB', { minimumFractionDigits: digits, maximumFractionDigits: digits });
    const ticks = Array.from({ length: n + 1 }, (_, i) => {
      const shown = Number((i * step).toFixed(6));
      return { value: shown * div, label: fmt.format(shown) };
    });
    return { ticks, top: ticks[n].value, unit };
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
    left = { kind: 'count' },
    right = { kind: 'count' },
    empty = 'No data points yet.',
    label,
    xStep,
    xAnchor = 0,
    xLabel = clockShort,
  }: {
    times: number[];
    series: ChartSeries[];
    domain: [number, number];
    height?: number;
    left?: AxisSpec;
    right?: AxisSpec;
    empty?: string;
    label: string;
    /** Distance between x ticks in milliseconds; by default it follows the span (minutes). */
    xStep?: number;
    /** A moment the x ticks are counted from (a tick every `xStep` after it); by default the epoch. */
    xAnchor?: number;
    /** How a moment reads on the x axis and in the read-out (default: the time of day). */
    xLabel?: (ms: number) => string;
  } = $props();

  let width = $state(600);
  let hover = $state<number | null>(null);

  const hasRight = $derived(series.some((s) => s.axis === 'r'));
  const padL = 46;
  const padR = $derived(hasRight ? 46 : 14);

  function maxOf(axis: 'l' | 'r'): number {
    let max = 0;
    for (const s of series) {
      if ((s.axis ?? 'l') !== axis) continue;
      for (const v of s.values) if (v > max) max = v;
    }
    return max;
  }
  const scaleL = $derived(axisScale(maxOf('l'), left));
  // The right axis uses as many intervals as the left one, so both line up with the gridlines.
  const scaleR = $derived(axisScale(maxOf('r'), right, scaleL.ticks.length - 1));
  const topL = $derived(scaleL.top);
  const topR = $derived(scaleR.top);
  const captions = $derived(scaleL.unit !== '' || (hasRight && scaleR.unit !== ''));
  const padT = $derived(captions ? 20 : 8);
  const padB = 24;
  const plotW = $derived(Math.max(10, width - padL - padR));
  const plotH = $derived(height - padT - padB);

  const x = (t: number) => padL + ((t - domain[0]) / Math.max(1, domain[1] - domain[0])) * plotW;
  const y = (v: number, top: number) => padT + plotH - Math.min(v / top, 1) * plotH;

  const xTicks = $derived.by(() => {
    const span = domain[1] - domain[0];
    const step = xStep ?? (span > 30 * 60_000 ? 10 * 60_000 : span > 10 * 60_000 ? 5 * 60_000 : 60_000);
    const first = xAnchor + Math.ceil((domain[0] - xAnchor) / step) * step;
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
  <!-- One series needs no legend: the heading of the block names it. -->
  <ul class="legend" class:single={series.length === 1}>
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
      {#each scaleL.ticks as t (t.value)}
        {@const gy = y(t.value, topL)}
        <line x1={padL} x2={padL + plotW} y1={gy} y2={gy} stroke="var(--line)" stroke-width="1" />
        <text x={padL - 8} y={gy + 4} text-anchor="end" class="tick">{t.label}</text>
      {/each}
      {#if hasRight}
        {#each scaleR.ticks as t (t.value)}
          <text x={padL + plotW + 8} y={y(t.value, topR) + 4} text-anchor="start" class="tick">{t.label}</text>
        {/each}
      {/if}
      {#if scaleL.unit}<text x={padL - 8} y={11} text-anchor="end" class="tick unit">{scaleL.unit}</text>{/if}
      {#if hasRight && scaleR.unit}<text x={padL + plotW + 8} y={11} text-anchor="start" class="tick unit">{scaleR.unit}</text>{/if}
      {#each xTicks as t (t)}
        <text x={x(t)} y={height - 6} text-anchor="middle" class="tick">{xLabel(t)}</text>
      {/each}

      {#each series as s (s.key)}
        {@const p = path(s)}
        {#if p}
          {#if s.area}<path d={p.area} fill={s.color} opacity="0.08" />{/if}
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
        <div class="when num">{xLabel(times[hover])}</div>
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
    font-size: var(--t-meta);
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }
  .legend strong {
    font-weight: 600;
  }
  .legend.single {
    display: none;
  }
  svg {
    display: block;
    touch-action: none;
  }
  .tick {
    font-size: var(--t-small);
    fill: var(--ink-2);
    font-variant-numeric: tabular-nums;
  }
  .tick.unit {
    font-weight: 500;
  }
  .empty {
    display: grid;
    place-items: center;
    background: var(--sunk);
    border-radius: var(--r-panel);
    color: var(--ink-2);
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
