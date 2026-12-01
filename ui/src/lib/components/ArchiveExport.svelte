<script lang="ts">
  // Clip export of the Archive tab: the range marked on the timeline (or typed here, or taken from
  // a programme), what it will contain (length, how much of it is recorded, gaps, an estimate of
  // the size) and the download. The file comes from the play listener's `archive-{from}-{duration}`
  // address, so the access rules of the stream decide who may download.
  import { bytes, dateTime, duration } from '../format';
  import { CLIP_FORMATS, clipRange } from '../dvrclip';
  import { estimateClip, type Span } from '../timeline';
  import Icon from './Icon.svelte';

  let {
    stream,
    base,
    ranges,
    archiveBytes,
    archiveSeconds,
    selection = $bindable(null),
    label = null,
    maxClipH = 6,
  }: {
    stream: string;
    /** Scheme, host and port of the play listener. */
    base: string;
    ranges: Span[];
    archiveBytes: number;
    archiveSeconds: number;
    /** The range to export, Unix milliseconds; shared with the timeline. */
    selection: Span | null;
    /** What the range is (a programme title), for the file hint. */
    label?: string | null;
    /** `settings.dvr.max_clip_h`; the server refuses longer ranges. */
    maxClipH?: number;
  } = $props();

  let format = $state(CLIP_FORMATS[0].key);
  const fmt = $derived(CLIP_FORMATS.find((f) => f.key === format) ?? CLIP_FORMATS[0]);

  // A datetime-local value in the browser's zone, with seconds.
  const pad = (n: number) => String(n).padStart(2, '0');
  function toLocal(ms: number): string {
    const d = new Date(ms);
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  }
  function fromLocal(v: string): number | null {
    const ms = new Date(v).getTime();
    return Number.isFinite(ms) ? ms : null;
  }
  function setEdge(edge: 'from' | 'to', v: string) {
    const ms = fromLocal(v);
    if (ms === null) return;
    const cur = selection ?? { from: ms, to: ms + 60_000 };
    const next = { ...cur, [edge]: ms } as Span;
    selection = next.to > next.from ? next : edge === 'from' ? { from: ms, to: ms + 60_000 } : { from: ms - 60_000, to: ms };
  }

  const est = $derived(selection ? estimateClip(ranges, selection, archiveBytes, archiveSeconds) : null);
  const range = $derived(selection ? clipRange(selection.from, selection.to) : null);
  const tooLong = $derived(range ? range.durationS > maxClipH * 3600 : false);
  const path = $derived(range ? fmt.path(stream, range.fromS, range.durationS) : null);
  const href = $derived(path ? base + path : null);
  const ready = $derived(!!href && !tooLong && (est?.recordedS ?? 0) > 0);
  const filename = $derived(range ? `${stream}-${range.fromS}-${range.durationS}.${fmt.ext}` : '');
</script>

<section class="export" aria-label="Export a clip" data-testid="archive-export">
  <h3>Export a clip</h3>
  <p class="t-meta lead">Mark a range on the timeline (Shift+drag, or I and O with the keyboard), pick a programme, or type the times.</p>

  <div class="fields">
    <label>
      <span class="t-label">From</span>
      <input
        type="datetime-local"
        step="1"
        class="field"
        aria-label="Clip from"
        value={selection ? toLocal(selection.from) : ''}
        onchange={(e) => setEdge('from', e.currentTarget.value)}
      />
    </label>
    <label>
      <span class="t-label">To</span>
      <input
        type="datetime-local"
        step="1"
        class="field"
        aria-label="Clip to"
        value={selection ? toLocal(selection.to) : ''}
        onchange={(e) => setEdge('to', e.currentTarget.value)}
      />
    </label>
    {#if CLIP_FORMATS.length > 1}
      <label>
        <span class="t-label">Format</span>
        <select class="field" aria-label="Clip format" bind:value={format}>
          {#each CLIP_FORMATS as f (f.key)}<option value={f.key}>{f.label}</option>{/each}
        </select>
      </label>
    {/if}
  </div>

  {#if selection && est && range}
    <dl class="facts" data-testid="export-estimate">
      {#if label}
        <div><dt>Programme</dt><dd>{label}</dd></div>
      {/if}
      <div><dt>Range</dt><dd class="num">{dateTime(selection.from)} to {dateTime(selection.to)}</dd></div>
      <div><dt>Length</dt><dd class="num">{duration(range.durationS)}</dd></div>
      <div>
        <dt>Recorded in it</dt>
        <dd class="num">{duration(est.recordedS)}{#if est.gaps > 0} <span class="t-small warn">with {est.gaps} {est.gaps === 1 ? 'gap' : 'gaps'}</span>{/if}</dd>
      </div>
      <div><dt>Size</dt><dd class="num">{est.bytes > 0 ? `about ${bytes(est.bytes)}` : '-'}</dd></div>
    </dl>
    {#if tooLong}
      <p class="t-meta bad" role="alert">The archive exports at most {maxClipH} {maxClipH === 1 ? 'hour' : 'hours'} at a time. Shorten the range.</p>
    {:else if est.recordedS === 0}
      <p class="t-meta warn" role="status">Nothing is recorded in this range. Move it onto a recorded part of the timeline.</p>
    {:else if est.gaps > 0}
      <p class="t-meta">The file holds only what is recorded; at each gap the clock of the stream jumps (a discontinuity).</p>
    {/if}
    <div class="actions">
      {#if ready && href}
        <a class="btn primary" {href} download={filename} data-testid="export-download"><Icon name="download" size={15} /> Download clip</a>
      {:else}
        <button type="button" class="btn primary" disabled><Icon name="download" size={15} /> Download clip</button>
      {/if}
      <button type="button" class="btn" onclick={() => (selection = null)}>Clear</button>
      <span class="t-small">The file is sent as it was recorded, without re-encoding.</span>
    </div>
  {:else}
    <p class="t-meta" data-testid="export-empty">No range marked yet.</p>
  {/if}
</section>

<style>
  .export {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  h3 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .lead {
    margin: 0;
  }
  .fields {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-3);
  }
  .fields label {
    display: grid;
    gap: 3px;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
    gap: var(--s-2) var(--s-4);
    margin: 0;
  }
  .facts dt {
    font-size: var(--t-small);
    color: var(--ink-3);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .warn {
    color: var(--warn);
  }
  .bad {
    color: var(--alarm);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
  }
  p {
    margin: 0;
  }
</style>
