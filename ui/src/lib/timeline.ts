// The math of the archive timeline (Archive tab of a stream): recorded ranges, holes and
// programmes mapped onto a window of time, zoom levels, panning, ticks, keyboard steps and the
// size estimate of a clip. Pure functions on Unix milliseconds, no DOM and no time zone of their
// own (the zone enters only through `offsetMin`), so they are unit tested (test/timeline.test.ts).

/** A span of time, Unix milliseconds; `to` is exclusive. */
export interface Span {
  from: number;
  to: number;
}

export type Zoom = 'hour' | 'day' | 'week';

export const ZOOMS: { key: Zoom; label: string; ms: number }[] = [
  { key: 'hour', label: 'Hour', ms: 3_600_000 },
  { key: 'day', label: 'Day', ms: 86_400_000 },
  { key: 'week', label: 'Week', ms: 7 * 86_400_000 },
];

export const zoomMs = (z: Zoom): number => ZOOMS.find((x) => x.key === z)?.ms ?? 3_600_000;

/** The zoom level whose window is the closest (in ratio) to `spanMs`; null when it is between two. */
export function zoomOf(spanMs: number): Zoom | null {
  const hit = ZOOMS.find((z) => Math.abs(z.ms - spanMs) / z.ms < 0.02);
  return hit?.key ?? null;
}

/** The smallest zoom level that shows the whole archive (the week when it is longer). */
export function autoZoom(archiveMs: number): Zoom {
  if (archiveMs <= 3_600_000) return 'hour';
  if (archiveMs <= 86_400_000) return 'day';
  return 'week';
}

/** Pixel position of `ms` in a window drawn `width` pixels wide (may lie outside 0..width). */
export function msToX(ms: number, view: Span, width: number): number {
  return ((ms - view.from) / (view.to - view.from)) * width;
}

/** The time at pixel `x`. */
export function xToMs(x: number, view: Span, width: number): number {
  return view.from + (x / width) * (view.to - view.from);
}

/** Moves a window of unchanged length into `bounds`. When it is longer than the bounds it ends at the bounds' end. */
export function clampView(view: Span, bounds: Span): Span {
  const len = view.to - view.from;
  if (len >= bounds.to - bounds.from) return { from: bounds.to - len, to: bounds.to };
  if (view.from < bounds.from) return { from: bounds.from, to: bounds.from + len };
  if (view.to > bounds.to) return { from: bounds.to - len, to: bounds.to };
  return view;
}

/** Drag by `dxPx` pixels: dragging to the right shows earlier time. */
export function panView(view: Span, dxPx: number, width: number, bounds: Span): Span {
  const shift = -(dxPx / width) * (view.to - view.from);
  return clampView({ from: view.from + shift, to: view.to + shift }, bounds);
}

/** A window of `spanMs` in which `anchor` stays at the same fraction of the width as before. */
export function zoomView(view: Span, spanMs: number, anchor: number, bounds: Span): Span {
  const len = view.to - view.from;
  const frac = len > 0 ? (anchor - view.from) / len : 0.5;
  const from = anchor - frac * spanMs;
  return clampView({ from, to: from + spanMs }, bounds);
}

/** Merges overlapping and touching spans; the answer is sorted. */
export function mergeSpans(spans: Span[]): Span[] {
  const sorted = spans.filter((s) => s.to > s.from).sort((a, b) => a.from - b.from);
  const out: Span[] = [];
  for (const s of sorted) {
    const last = out[out.length - 1];
    if (last && s.from <= last.to) last.to = Math.max(last.to, s.to);
    else out.push({ ...s });
  }
  return out;
}

/** The gaps between recorded ranges (time that lies between the oldest and the newest data but is not recorded). */
export function holesOf(ranges: Span[]): Span[] {
  const merged = mergeSpans(ranges);
  const holes: Span[] = [];
  for (let i = 1; i < merged.length; i++) holes.push({ from: merged[i - 1].to, to: merged[i].from });
  return holes;
}

/** A span placed in a window as fractions of its width (0..1); `cutStart`/`cutEnd`: it reaches past that edge. */
export interface Placed<T extends Span> {
  item: T;
  left: number;
  width: number;
  cutStart: boolean;
  cutEnd: boolean;
}

/** The spans that touch the window, placed in it. Spans outside it are left out. */
export function place<T extends Span>(items: T[], view: Span): Placed<T>[] {
  const len = view.to - view.from;
  const out: Placed<T>[] = [];
  for (const item of items) {
    if (item.to <= view.from || item.from >= view.to) continue;
    const a = Math.max(item.from, view.from);
    const b = Math.min(item.to, view.to);
    out.push({ item, left: (a - view.from) / len, width: (b - a) / len, cutStart: item.from < view.from, cutEnd: item.to > view.to });
  }
  return out;
}

/** A programme of the guide in the form the timeline needs. */
export interface ProgrammeSpan extends Span {
  title: string;
  recorded: 'full' | 'partial' | 'none';
}

export interface PlacedProgramme<T extends Span> extends Placed<T> {
  /** Row of the lane (0 = first): programmes that overlap in time go on separate rows. */
  row: number;
  /** The label fits in the box at this width (see `minLabelPx`). */
  labelled: boolean;
}

/** Programmes in the window with a row each (greedy, in start order) and whether their title fits. */
export function layoutProgrammes<T extends Span>(items: T[], view: Span, width: number, minLabelPx = 56): PlacedProgramme<T>[] {
  const placed = place([...items].sort((a, b) => a.from - b.from || a.to - b.to), view);
  const rowEnds: number[] = [];
  return placed.map((p) => {
    let row = rowEnds.findIndex((end) => end <= p.item.from);
    if (row < 0) {
      row = rowEnds.length;
      rowEnds.push(p.item.to);
    } else rowEnds[row] = p.item.to;
    return { ...p, row, labelled: p.width * width >= minLabelPx };
  });
}

/** Seconds of `span` that are recorded. */
export function coverage(ranges: Span[], span: Span): number {
  let ms = 0;
  for (const r of mergeSpans(ranges)) {
    const a = Math.max(r.from, span.from);
    const b = Math.min(r.to, span.to);
    if (b > a) ms += b - a;
  }
  return ms / 1000;
}

/** Gaps of the recording inside `span`, between the first and the last recorded moment in it. */
export function gapsIn(ranges: Span[], span: Span): number {
  const inside = mergeSpans(ranges)
    .map((r) => ({ from: Math.max(r.from, span.from), to: Math.min(r.to, span.to) }))
    .filter((r) => r.to > r.from);
  return Math.max(0, inside.length - 1);
}

export interface ClipEstimate {
  /** Length of the chosen range, seconds. */
  durationS: number;
  /** Seconds of it that are recorded. */
  recordedS: number;
  /** Gaps in the recording inside the range. */
  gaps: number;
  /** Estimated size in bytes of the exported file (average size of the archive per second times the recorded seconds). */
  bytes: number;
}

export function estimateClip(ranges: Span[], span: Span, archiveBytes: number, archiveSeconds: number): ClipEstimate {
  const recordedS = coverage(ranges, span);
  const rate = archiveSeconds > 0 ? archiveBytes / archiveSeconds : 0;
  return { durationS: Math.max(0, (span.to - span.from) / 1000), recordedS, gaps: gapsIn(ranges, span), bytes: Math.round(rate * recordedS) };
}

/** Where a click at `ms` can play: inside a range as it is, in a hole at the start of the next range. Null: nothing recorded at or after it. */
export function playableAt(ms: number, ranges: Span[]): { ms: number; moved: 'hole' | 'before' | null } | null {
  const merged = mergeSpans(ranges);
  if (merged.length === 0) return null;
  for (let i = 0; i < merged.length; i++) {
    const r = merged[i];
    if (ms >= r.from && ms < r.to) return { ms, moved: null };
    if (ms < r.from) return { ms: r.from, moved: i === 0 ? 'before' : 'hole' };
  }
  return null;
}

/** Step of an arrow key: about 1/120 of the window, at least a second, rounded to a plain number of seconds (`coarse`: ten times that). */
export function keyStep(view: Span, coarse: boolean): number {
  const seconds = Math.max(1, (view.to - view.from) / 1000 / 120);
  const nice = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200];
  const step = nice.find((n) => n >= seconds) ?? 7200;
  return (coarse ? step * 10 : step) * 1000;
}

export interface Tick {
  ms: number;
  label: string;
  /** A tick that starts a new day (or another larger unit): drawn stronger. */
  major: boolean;
}

const STEPS_S = [1, 5, 10, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const pad = (n: number) => String(n).padStart(2, '0');

/** Offset of the browser's zone from UTC at `ms`, in minutes (east is positive). */
export const localOffsetMin = (ms: number): number => -new Date(ms).getTimezoneOffset();

/** The ticks of a window, on round local times; at most about `maxTicks` of them. */
export function ticks(view: Span, maxTicks: number, offsetMin: (ms: number) => number = localOffsetMin): Tick[] {
  const lenS = (view.to - view.from) / 1000;
  const stepS = STEPS_S.find((s) => lenS / s <= Math.max(2, maxTicks)) ?? 172800;
  const step = stepS * 1000;
  const out: Tick[] = [];
  // Work in "local wall-clock milliseconds" so that the rounding follows the zone.
  const first = Math.ceil((view.from + offsetMin(view.from) * 60_000) / step) * step;
  for (let local = first; ; local += step) {
    // The zone offset at the tick itself (it differs from the window start across a DST change).
    let ms = local - offsetMin(local) * 60_000;
    ms = local - offsetMin(ms) * 60_000;
    if (ms >= view.to) break;
    if (ms < view.from) continue;
    const d = new Date(local);
    const midnight = local % 86_400_000 === 0;
    let label: string;
    if (stepS >= 86400) label = `${DAYS[d.getUTCDay()]} ${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]}`;
    else if (midnight) label = `${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]}`;
    else if (stepS < 60) label = `${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`;
    else label = `${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}`;
    out.push({ ms, label, major: midnight || stepS >= 86400 });
  }
  return out;
}

/** "2026-11-30 12:00:05 UTC": the hover text of a time shown in the browser's zone. */
export function utcText(ms: number): string {
  const d = new Date(ms);
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())} UTC`;
}
