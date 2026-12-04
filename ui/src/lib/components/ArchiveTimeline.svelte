<script lang="ts">
  // The timeline of an archive: a window (an hour, a day or a week) on the retention of a stream
  // with the recorded ranges, the holes between them, the programmes of the guide, a marker for
  // now and one for what is playing. A click plays from there, dragging moves the window,
  // Shift+drag marks a range for export. It is one slider for the keyboard: arrow keys move the
  // cursor, Enter plays, I and O mark the start and end of a clip, + and - zoom, Home and End jump
  // to the oldest and newest recording.
  import { onDestroy } from 'svelte';
  import { clockShort, dateTime, duration } from '../format';
  import { createThumbLoader, thumbLeft, THUMB_WIDTH } from '../thumbs';
  import {
    ZOOMS,
    clampView,
    holesOf,
    keyStep,
    layoutProgrammes,
    localOffsetMin,
    mergeSpans,
    panView,
    place,
    ticks,
    utcText,
    xToMs,
    zoomMs,
    zoomOf,
    zoomView,
    type ProgrammeSpan,
    type Span,
    type Zoom,
  } from '../timeline';

  export interface TimelineProgramme extends ProgrammeSpan {
    key: string;
  }

  let {
    ranges,
    remote = [],
    programmes = [],
    now,
    archiveFrom,
    view = $bindable(),
    follow = $bindable(true),
    cursor = $bindable(null),
    selection = $bindable(null),
    playing = null,
    activeKey = null,
    thumbUrl,
    onplay,
    onprogramme,
  }: {
    ranges: Span[];
    /** Ranges that only an upstream holds (drawn apart; they play through the link). */
    remote?: Span[];
    programmes?: TimelineProgramme[];
    /** The current time, Unix milliseconds (refreshed by the page). */
    now: number;
    /** Start of the oldest recording, Unix milliseconds (the retention window begins there). */
    archiveFrom: number | null;
    /** The window on screen. */
    view: Span;
    /** The window follows the present while it is on. */
    follow?: boolean;
    cursor?: number | null;
    selection?: Span | null;
    /** The time that is playing now, for its marker. */
    playing?: number | null;
    activeKey?: string | null;
    /** The address of the archive picture at a Unix second; without it no picture follows the pointer. */
    thumbUrl?: (sec: number) => string;
    onplay: (ms: number) => void;
    onprogramme: (p: TimelineProgramme) => void;
  } = $props();

  let width = $state(900);
  let surface = $state<HTMLDivElement | undefined>();

  const bounds = $derived<Span>({ from: Math.min(archiveFrom ?? now - zoomMs('hour'), now) - 60_000, to: now + (view.to - view.from) * 0.02 });
  const zoom = $derived<Zoom | null>(zoomOf(view.to - view.from));
  const hole = $derived(holesOf(ranges));
  const recordedBars = $derived(place(mergeSpans(ranges), view));
  const remoteBars = $derived(place(mergeSpans(remote), view));
  const holeBars = $derived(place(hole, view));
  const grid = $derived(ticks(view, Math.max(3, Math.floor(width / 96))));
  const lanes = $derived(layoutProgrammes(programmes, view, width));
  const rows = $derived(lanes.reduce((n, l) => Math.max(n, l.row + 1), 1));
  const pct = (f: number) => `${(f * 100).toFixed(3)}%`;
  const at = (ms: number) => pct((ms - view.from) / (view.to - view.from));
  const visible = (ms: number | null): ms is number => ms !== null && ms >= view.from && ms <= view.to;

  // The window follows the present until somebody moves it.
  $effect(() => {
    if (follow) {
      const len = view.to - view.from;
      const end = now + len * 0.02;
      if (view.to !== end) view = { from: end - len, to: end };
    }
  });

  function setZoom(z: Zoom, anchor?: number) {
    const keep = anchor ?? (follow ? now : cursor ?? (view.from + view.to) / 2);
    view = zoomView(view, zoomMs(z), keep, bounds);
  }
  function zoomBy(factor: number) {
    const span = Math.min(Math.max((view.to - view.from) * factor, 60_000), zoomMs('week'));
    follow = false;
    view = zoomView(view, span, cursor ?? (view.from + view.to) / 2, bounds);
  }
  function goNow() {
    follow = true;
  }
  function shift(dir: -1 | 1) {
    follow = false;
    const w = view.to - view.from;
    view = clampView({ from: view.from + (dir * w) / 2, to: view.to + (dir * w) / 2 }, bounds);
  }

  // Pointer: a click plays, a drag moves the window, Shift+drag marks a range.
  let drag = $state<{ x: number; from: number; at: number; moved: boolean; mark: boolean } | null>(null);
  let marking = $state<Span | null>(null);
  const DRAG_PX = 4;

  function xIn(e: PointerEvent): number {
    const box = surface!.getBoundingClientRect();
    return e.clientX - box.left;
  }
  function down(e: PointerEvent) {
    if (e.button !== 0 || !surface) return;
    surface.setPointerCapture(e.pointerId);
    const x = xIn(e);
    drag = { x, from: view.from, at: xToMs(x, view, width), moved: false, mark: e.shiftKey };
  }
  function move(e: PointerEvent) {
    if (!surface) return;
    const x = xIn(e);
    hoverMs = xToMs(x, view, width);
    if (!drag) return;
    if (!drag.moved && Math.abs(x - drag.x) < DRAG_PX) return;
    drag.moved = true;
    if (drag.mark) {
      const a = drag.at;
      const b = xToMs(x, view, width);
      marking = { from: Math.min(a, b), to: Math.max(a, b) };
    } else {
      follow = false;
      view = panView({ from: drag.from, to: drag.from + (view.to - view.from) }, x - drag.x, width, bounds);
    }
  }
  function up(e: PointerEvent) {
    if (!drag) return;
    const was = drag;
    drag = null;
    surface?.releasePointerCapture(e.pointerId);
    if (was.mark && marking) {
      if (marking.to - marking.from >= 1000) selection = marking;
      marking = null;
    } else if (!was.moved) {
      const ms = xToMs(xIn(e), view, width);
      cursor = ms;
      surface?.focus();
      onplay(ms);
    }
  }

  let hoverMs = $state<number | null>(null);

  // A small picture of the recording above the pointer (or, from the keyboard, the cursor). It
  // is asked for once the pointer rests, a request the pointer has left is dropped, and nothing
  // is drawn when the archive cannot make the picture (no ffmpeg, no right, nothing there).
  let focused = $state(false);
  let thumb = $state<{ sec: number; src: string } | null>(null);
  const loader = createThumbLoader({
    url: (sec) => thumbUrl?.(sec) ?? '',
    show: (shown) => (thumb = shown),
    make: () => new Image(),
  });
  onDestroy(() => loader.destroy());
  const thumbMs = $derived.by(() => {
    if (!thumbUrl || drag?.moved) return null;
    const ms = hoverMs ?? (focused ? cursor : null);
    return ms !== null && [...ranges, ...remote].some((r) => ms >= r.from && ms < r.to) ? ms : null;
  });
  $effect(() => {
    loader.want(thumbMs === null ? null : Math.floor(thumbMs / 1000));
  });
  const thumbX = $derived(thumbMs === null ? 0 : thumbLeft(((thumbMs - view.from) / (view.to - view.from)) * width, width));

  // Keyboard.
  function keep(ms: number) {
    // Scroll the window when the cursor leaves it.
    if (ms < view.from || ms > view.to) {
      follow = false;
      const w = view.to - view.from;
      view = clampView({ from: ms - w / 2, to: ms + w / 2 }, bounds);
    }
  }
  function key(e: KeyboardEvent) {
    const base = cursor ?? (follow ? now : (view.from + view.to) / 2);
    const step = keyStep(view, e.shiftKey);
    const lo = archiveFrom ?? view.from;
    const set = (ms: number) => {
      cursor = Math.min(Math.max(ms, lo), now);
      keep(cursor);
      e.preventDefault();
    };
    switch (e.key) {
      case 'ArrowLeft':
        return set(base - step);
      case 'ArrowRight':
        return set(base + step);
      case 'PageUp':
        return set(base - (view.to - view.from) / 2);
      case 'PageDown':
        return set(base + (view.to - view.from) / 2);
      case 'Home':
        return set(lo);
      case 'End':
        return set(now);
      case 'Enter':
      case ' ':
        e.preventDefault();
        if (cursor === null) cursor = base;
        return onplay(cursor);
      case '+':
      case '=':
        e.preventDefault();
        return zoomBy(0.5);
      case '-':
      case '_':
        e.preventDefault();
        return zoomBy(2);
      case 'i':
      case 'I':
        e.preventDefault();
        return mark('in', base);
      case 'o':
      case 'O':
        e.preventDefault();
        return mark('out', base);
      case 'Escape':
        if (selection) {
          selection = null;
          e.preventDefault();
        }
        return;
    }
  }
  function mark(which: 'in' | 'out', ms: number) {
    const cur = selection;
    const start = which === 'in' ? ms : (cur?.from ?? ms - 60_000);
    const end = which === 'out' ? ms : (cur?.to ?? ms + 60_000);
    selection = end > start ? { from: start, to: end } : { from: Math.min(start, end), to: Math.max(start, end) };
  }

  const valueText = $derived(cursor === null ? 'no moment chosen' : `${dateTime(cursor)}${ranges.some((r) => cursor! >= r.from && cursor! < r.to) ? '' : ', not recorded'}`);
  const shown = $derived(marking ?? selection);
</script>

<div class="tl" bind:clientWidth={width}>
  <div class="bar" role="toolbar" aria-label="Timeline controls">
    <div class="seg" role="group" aria-label="Zoom">
      {#each ZOOMS as z (z.key)}
        <button type="button" aria-pressed={zoom === z.key} onclick={() => setZoom(z.key)}>{z.label}</button>
      {/each}
    </div>
    <button type="button" class="btn small" onclick={() => zoomBy(0.5)} aria-label="Zoom in" title="Zoom in (+)">+</button>
    <button type="button" class="btn small" onclick={() => zoomBy(2)} aria-label="Zoom out" title="Zoom out (-)">&minus;</button>
    <button type="button" class="btn small" onclick={() => shift(-1)} aria-label="Earlier" title="Move the window earlier">&lsaquo;</button>
    <button type="button" class="btn small" onclick={() => shift(1)} aria-label="Later" title="Move the window later">&rsaquo;</button>
    <button type="button" class="btn small" onclick={goNow} disabled={follow}>Now</button>
    <span class="span t-small" data-testid="timeline-span">{duration((view.to - view.from) / 1000)} shown</span>
    <ul class="legend t-small" aria-label="Legend">
      <li><i class="k rec"></i>Recorded</li>
      <li><i class="k hole"></i>Hole</li>
      {#if remote.length > 0}<li><i class="k rem"></i>At the upstream</li>{/if}
    </ul>
  </div>

  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div
    class="surface"
    bind:this={surface}
    role="slider"
    tabindex="0"
    aria-label="Archive timeline"
    aria-orientation="horizontal"
    aria-valuemin={Math.round(bounds.from / 1000)}
    aria-valuemax={Math.round(now / 1000)}
    aria-valuenow={cursor === null ? undefined : Math.round(cursor / 1000)}
    aria-valuetext={valueText}
    aria-describedby="tl-help"
    data-testid="archive-timeline"
    data-zoom={zoom ?? 'custom'}
    onpointerdown={down}
    onpointermove={move}
    onpointerup={up}
    onpointercancel={() => {
      drag = null;
      marking = null;
    }}
    onpointerleave={() => (hoverMs = null)}
    onfocus={() => (focused = true)}
    onblur={() => (focused = false)}
    onkeydown={key}
  >
    {#if thumb && thumbMs !== null}
      <span class="thumb" style:left="{thumbX}px" style:width="{THUMB_WIDTH}px" aria-hidden="true" data-testid="timeline-thumb"><img src={thumb.src} alt="" /></span>
    {/if}
    <div class="ruler" aria-hidden="true">
      {#each grid as t (t.ms)}
        <span class="tick" class:major={t.major} style:left={at(t.ms)}><span class="lbl">{t.label}</span></span>
      {/each}
    </div>
    <div class="track" aria-hidden="true">
      {#each grid as t (t.ms)}<span class="grid" class:major={t.major} style:left={at(t.ms)}></span>{/each}
      {#each holeBars as h (h.item.from)}
        <span class="hole" style:left={pct(h.left)} style:width={pct(h.width)} title="Nothing recorded from {dateTime(h.item.from)} to {dateTime(h.item.to)} ({duration((h.item.to - h.item.from) / 1000)})" data-testid="timeline-hole"></span>
      {/each}
      {#each remoteBars as r (r.item.from)}
        <span class="rem" style:left={pct(r.left)} style:width={pct(r.width)} data-testid="timeline-remote"></span>
      {/each}
      {#each recordedBars as r (r.item.from)}
        <span
          class="rec"
          class:cut-start={r.cutStart}
          class:cut-end={r.cutEnd}
          style:left={pct(r.left)}
          style:width={pct(r.width)}
          title="Recorded {dateTime(r.item.from)} to {dateTime(r.item.to)} ({duration((r.item.to - r.item.from) / 1000)}) - {utcText(r.item.from)}"
          data-testid="timeline-range"
        ></span>
      {/each}
      {#if shown}
        <span class="sel" style:left={at(Math.max(shown.from, view.from))} style:width={pct(Math.max(0, Math.min(shown.to, view.to) - Math.max(shown.from, view.from)) / (view.to - view.from))} data-testid="timeline-selection"></span>
      {/if}
      {#if visible(now)}<span class="now" style:left={at(now)} title="Now"></span>{/if}
      {#if visible(playing)}<span class="playing" style:left={at(playing)} title="Playing {dateTime(playing)}"></span>{/if}
      {#if visible(cursor)}<span class="cursor" style:left={at(cursor)} title="{dateTime(cursor)} - {utcText(cursor)}"></span>{/if}
      {#if hoverMs !== null && !drag?.moved}
        <span class="hover" style:left={at(hoverMs)}><span class="tip" title={utcText(hoverMs)}>{dateTime(hoverMs)}</span></span>
      {/if}
    </div>
  </div>

  {#if programmes.length > 0}
    <ul class="guide" style:height="{rows * 30}px" aria-label="Programmes">
      {#each lanes as l (l.item.key)}
        <li style:left={pct(l.left)} style:width={pct(l.width)} style:top="{l.row * 30}px">
          <button
            type="button"
            class="prog {l.item.recorded}"
            class:active={activeKey === l.item.key}
            class:cut-start={l.cutStart}
            class:cut-end={l.cutEnd}
            title="{l.item.title}, {clockShort(l.item.from)} to {clockShort(l.item.to)}{l.item.recorded === 'none' ? ' (not recorded)' : l.item.recorded === 'partial' ? ' (partly recorded)' : ''} - {utcText(l.item.from)}"
            aria-label="{l.item.title}, {clockShort(l.item.from)} to {clockShort(l.item.to)}, {l.item.recorded === 'none' ? 'not recorded' : l.item.recorded === 'partial' ? 'partly recorded' : 'recorded'}"
            disabled={l.item.recorded === 'none'}
            onclick={() => onprogramme(l.item)}
            data-testid="timeline-programme"
          >
            {#if l.labelled}<span>{l.item.title}</span>{/if}
          </button>
        </li>
      {/each}
    </ul>
  {/if}

  <p id="tl-help" class="help t-small">
    Click to play from that moment. Drag to move the window, Shift+drag to mark a clip. With the keyboard: arrow keys move the cursor (Shift: ten times
    further), Enter plays, I and O mark the start and end of a clip, + and - zoom, Home and End go to the oldest and newest recording.
    Times are in your time zone; hover for UTC.
  </p>
</div>

<style>
  .tl {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
  }
  .seg {
    display: inline-flex;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-control);
    overflow: hidden;
  }
  .seg button {
    padding: 4px var(--s-3);
    background: var(--paper);
    border: 0;
    border-right: 1px solid var(--line);
    font: inherit;
    font-size: var(--t-meta);
    color: var(--ink-2);
    cursor: pointer;
  }
  .seg button:last-child {
    border-right: 0;
  }
  .seg button[aria-pressed='true'] {
    background: var(--navy-tint);
    color: var(--navy);
    font-weight: 600;
  }
  .span {
    color: var(--ink-3);
  }
  .legend {
    display: flex;
    gap: var(--s-3);
    list-style: none;
    margin: 0 0 0 auto;
    padding: 0;
    color: var(--ink-2);
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .k {
    width: 14px;
    height: 8px;
    border-radius: 2px;
    display: inline-block;
  }
  .k.rec {
    background: var(--navy);
  }
  .k.hole {
    background: repeating-linear-gradient(135deg, var(--alarm-tint) 0 3px, var(--paper) 3px 6px);
    border: 1px solid var(--alarm);
  }
  .k.rem {
    background: var(--wait);
    opacity: 0.55;
  }
  .surface {
    position: relative;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-panel);
    background: var(--paper);
    cursor: crosshair;
    user-select: none;
    touch-action: pan-y;
    outline-offset: 2px;
  }
  .surface:focus-visible {
    outline: 2px solid var(--navy);
  }
  .thumb {
    position: absolute;
    bottom: calc(100% + 6px);
    z-index: 2;
    display: block;
    padding: 2px;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-control);
    background: var(--paper);
    box-shadow: 0 2px 8px color-mix(in srgb, var(--ink) 14%, transparent);
    pointer-events: none;
    box-sizing: content-box;
  }
  .thumb img {
    display: block;
    width: 100%;
    height: auto;
    border-radius: 2px;
  }
  .ruler {
    position: relative;
    height: 22px;
    border-bottom: 1px solid var(--line);
    overflow: hidden;
  }
  .tick {
    position: absolute;
    top: 0;
    bottom: 0;
    border-left: 1px solid var(--line-strong);
  }
  .tick.major {
    border-left-color: var(--ink-3);
  }
  .lbl {
    position: absolute;
    top: 3px;
    left: 4px;
    font-size: var(--t-small);
    color: var(--ink-2);
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .track {
    position: relative;
    height: 56px;
    overflow: hidden;
    border-radius: 0 0 var(--r-panel) var(--r-panel);
  }
  .grid {
    position: absolute;
    top: 0;
    bottom: 0;
    border-left: 1px solid var(--line);
  }
  .grid.major {
    border-left-color: var(--line-strong);
  }
  .track .rec,
  .track .rem,
  .track .hole {
    position: absolute;
    top: 10px;
    height: 36px;
    min-width: 2px;
  }
  .track .rec {
    background: var(--navy);
    border-radius: 3px;
  }
  .rec.cut-start {
    border-top-left-radius: 0;
    border-bottom-left-radius: 0;
  }
  .rec.cut-end {
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
  }
  .track .rem {
    background: var(--wait);
    opacity: 0.45;
    top: 16px;
    height: 24px;
  }
  .track .hole {
    background: repeating-linear-gradient(135deg, var(--alarm-tint) 0 4px, var(--paper) 4px 8px);
    border-top: 1px solid var(--alarm);
    border-bottom: 1px solid var(--alarm);
  }
  .sel {
    position: absolute;
    top: 0;
    bottom: 0;
    background: color-mix(in srgb, var(--warn) 22%, transparent);
    border-left: 2px solid var(--warn);
    border-right: 2px solid var(--warn);
    pointer-events: none;
  }
  .now,
  .cursor,
  .playing,
  .hover {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 0;
    pointer-events: none;
  }
  .now {
    border-left: 2px solid var(--onair);
  }
  .cursor {
    border-left: 2px solid var(--ink);
  }
  .playing {
    border-left: 2px dashed var(--accent);
  }
  .hover {
    border-left: 1px dotted var(--ink-3);
  }
  .tip {
    position: absolute;
    top: 2px;
    left: 4px;
    padding: 1px 5px;
    border-radius: 3px;
    background: var(--ink);
    color: var(--paper);
    font-size: var(--t-small);
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .guide {
    position: relative;
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .guide li {
    position: absolute;
    height: 28px;
    padding-right: 2px;
    box-sizing: border-box;
  }
  .prog {
    width: 100%;
    height: 100%;
    padding: 0 6px;
    border: 1px solid var(--navy-edge);
    border-radius: 4px;
    background: var(--navy-tint);
    color: var(--navy);
    font: inherit;
    font-size: var(--t-meta);
    text-align: left;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
    cursor: pointer;
  }
  .prog span {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .prog.partial {
    background: repeating-linear-gradient(135deg, var(--navy-tint) 0 6px, var(--paper) 6px 9px);
  }
  .prog.none {
    background: var(--off-tint);
    border-style: dashed;
    border-color: var(--line-strong);
    color: var(--ink-3);
    cursor: default;
  }
  .prog.active {
    border-color: var(--navy);
    box-shadow: inset 0 0 0 1px var(--navy);
  }
  .prog.cut-start {
    border-left-style: dotted;
  }
  .prog.cut-end {
    border-right-style: dotted;
  }
  .prog:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 1px;
  }
  .help {
    margin: 0;
    color: var(--ink-3);
  }
</style>
