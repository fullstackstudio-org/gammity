<script lang="ts">
  // A tiny line chart of the last samples (SVG, no library). The scale starts at zero so a
  // dropping bitrate is visible as a dropping line.
  let {
    values,
    width = 110,
    height = 26,
    color = 'var(--accent)',
    max = 0,
    label = 'Bitrate van de laatste minuut',
  }: {
    values: number[];
    width?: number;
    height?: number;
    color?: string;
    /** Fixed top of the scale; 0 scales to the data. */
    max?: number;
    label?: string;
  } = $props();

  const pad = 2;
  const geometry = $derived.by(() => {
    const n = values.length;
    if (n < 2) return null;
    const top = max > 0 ? max : Math.max(...values, 1);
    const w = width - pad * 2;
    const h = height - pad * 2;
    const points = values.map((v, i) => {
      const x = pad + (i / (n - 1)) * w;
      const y = pad + h - Math.min(v / top, 1) * h;
      return [x, y] as const;
    });
    const line = points.map(([x, y]) => `${x.toFixed(1)},${y.toFixed(1)}`).join(' ');
    const [firstX] = points[0];
    const [lastX, lastY] = points[n - 1];
    const area = `${firstX.toFixed(1)},${height - pad} ${line} ${lastX.toFixed(1)},${height - pad}`;
    return { line, area, lastX, lastY };
  });
</script>

<svg {width} {height} viewBox="0 0 {width} {height}" role="img" aria-label={label} class="block shrink-0">
  <line x1={pad} y1={height - pad} x2={width - pad} y2={height - pad} stroke="var(--border)" stroke-width="1" />
  {#if geometry}
    <polygon points={geometry.area} fill={color} opacity="0.14" />
    <polyline
      points={geometry.line}
      fill="none"
      stroke={color}
      stroke-width="1.5"
      stroke-linejoin="round"
      stroke-linecap="round"
    />
    <circle cx={geometry.lastX} cy={geometry.lastY} r="2" fill={color} />
  {/if}
</svg>
