// The math of the archive timeline: ranges and pixels, zoom and pan, holes, programme rows, ticks,
// keyboard steps and the clip estimate.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  autoZoom,
  clampView,
  estimateClip,
  gapsIn,
  holesOf,
  keyStep,
  layoutProgrammes,
  mergeSpans,
  msToX,
  panView,
  place,
  playableAt,
  ticks,
  utcText,
  xToMs,
  zoomMs,
  zoomOf,
  zoomView,
} from '../src/lib/timeline.ts';
import { CLIP_FORMATS, clipRange, eventPath, vodPath } from '../src/lib/dvrclip.ts';

const H = 3_600_000;
const T0 = Date.UTC(2026, 10, 30, 12, 0, 0); // 2026-11-30 12:00:00 UTC
const utc = () => 0;

test('pixels and time convert both ways', () => {
  const view = { from: T0, to: T0 + H };
  assert.equal(msToX(T0, view, 600), 0);
  assert.equal(msToX(T0 + H / 2, view, 600), 300);
  assert.equal(msToX(T0 + 2 * H, view, 600), 1200);
  assert.equal(xToMs(150, view, 600), T0 + H / 4);
  for (const x of [0, 17, 333, 600]) assert.equal(Math.round(msToX(xToMs(x, view, 600), view, 600)), x);
});

test('zoom levels: spans, recognising one, and the first that shows the archive', () => {
  assert.equal(zoomMs('hour'), H);
  assert.equal(zoomMs('day'), 24 * H);
  assert.equal(zoomMs('week'), 168 * H);
  assert.equal(zoomOf(24 * H), 'day');
  assert.equal(zoomOf(5 * H), null);
  assert.equal(autoZoom(10 * 60_000), 'hour');
  assert.equal(autoZoom(H), 'hour');
  assert.equal(autoZoom(H + 1), 'day');
  assert.equal(autoZoom(3 * 24 * H), 'week');
});

test('a window is moved into the bounds, never resized', () => {
  const bounds = { from: T0, to: T0 + 10 * H };
  assert.deepEqual(clampView({ from: T0 - H, to: T0 }, bounds), { from: T0, to: T0 + H });
  assert.deepEqual(clampView({ from: T0 + 9.5 * H, to: T0 + 10.5 * H }, bounds), { from: T0 + 9 * H, to: T0 + 10 * H });
  const inside = { from: T0 + H, to: T0 + 2 * H };
  assert.equal(clampView(inside, bounds), inside);
  // A window longer than the bounds ends at their end (the empty part is on the left).
  assert.deepEqual(clampView({ from: T0, to: T0 + 24 * H }, bounds), { from: T0 + 10 * H - 24 * H, to: T0 + 10 * H });
});

test('dragging right shows earlier time and stops at the bounds', () => {
  const bounds = { from: T0, to: T0 + 10 * H };
  const view = { from: T0 + 5 * H, to: T0 + 6 * H };
  const moved = panView(view, 300, 600, bounds); // half a window to the right
  assert.deepEqual(moved, { from: T0 + 4.5 * H, to: T0 + 5.5 * H });
  assert.deepEqual(panView(view, 100_000, 600, bounds), { from: T0, to: T0 + H });
  assert.deepEqual(panView(view, -100_000, 600, bounds), { from: T0 + 9 * H, to: T0 + 10 * H });
});

test('zooming keeps the time under the pointer where it was', () => {
  const bounds = { from: T0 - 100 * H, to: T0 + 100 * H };
  const view = { from: T0, to: T0 + 24 * H };
  const anchor = T0 + 6 * H; // a quarter of the way
  const zoomed = zoomView(view, H, anchor, bounds);
  assert.equal(zoomed.to - zoomed.from, H);
  assert.equal((anchor - zoomed.from) / H, 0.25);
  // Zooming out near the end of the bounds is moved back in.
  const out = zoomView({ from: T0 + 99 * H, to: T0 + 100 * H }, 24 * H, T0 + 99.5 * H, bounds);
  assert.equal(out.to, T0 + 100 * H);
});

test('ranges merge, and the holes are the gaps between them', () => {
  const ranges = [
    { from: T0 + 2 * H, to: T0 + 3 * H },
    { from: T0, to: T0 + H },
    { from: T0 + 0.5 * H, to: T0 + 1.5 * H },
    { from: T0 + 3 * H, to: T0 + 4 * H },
  ];
  assert.deepEqual(mergeSpans(ranges), [
    { from: T0, to: T0 + 1.5 * H },
    { from: T0 + 2 * H, to: T0 + 4 * H },
  ]);
  assert.deepEqual(holesOf(ranges), [{ from: T0 + 1.5 * H, to: T0 + 2 * H }]);
  assert.deepEqual(holesOf([{ from: T0, to: T0 + H }]), []);
  assert.deepEqual(holesOf([]), []);
});

test('placing ranges: fractions of the window and the edges they run past', () => {
  const view = { from: T0, to: T0 + H };
  const placed = place(
    [
      { from: T0 - H, to: T0 - 1 }, // before the window
      { from: T0 - 600_000, to: T0 + 600_000 }, // runs in at the left
      { from: T0 + 0.5 * H, to: T0 + 0.75 * H },
      { from: T0 + 0.9 * H, to: T0 + 2 * H }, // runs out at the right
      { from: T0 + H, to: T0 + 2 * H }, // after
    ],
    view,
  );
  assert.equal(placed.length, 3);
  assert.deepEqual([placed[0].left, placed[0].width, placed[0].cutStart, placed[0].cutEnd], [0, 1 / 6, true, false]);
  assert.deepEqual([placed[1].left, placed[1].width, placed[1].cutStart], [0.5, 0.25, false]);
  assert.ok(Math.abs(placed[2].left - 0.9) < 1e-12 && Math.abs(placed[2].width - 0.1) < 1e-12 && placed[2].cutEnd);
});

test('programmes: back to back ones share a row, overlapping ones get another, narrow ones lose the title', () => {
  const view = { from: T0, to: T0 + H };
  const p = (from: number, to: number, title: string) => ({ from, to, title, recorded: 'full' as const });
  const laid = layoutProgrammes(
    [p(T0 + 30 * 60_000, T0 + 40 * 60_000, 'B'), p(T0, T0 + 30 * 60_000, 'A'), p(T0 + 35 * 60_000, T0 + 36 * 60_000, 'C overlaps B'), p(T0 + 40 * 60_000, T0 + 41 * 60_000, 'D short')],
    view,
    600,
  );
  assert.deepEqual(
    laid.map((l) => [l.item.title, l.row]),
    [
      ['A', 0],
      ['B', 0],
      ['C overlaps B', 1],
      ['D short', 0],
    ],
  );
  // 10 minutes of a 600 px hour is 100 px: labelled; one minute is 10 px: not.
  assert.equal(laid[1].labelled, true);
  assert.equal(laid[3].labelled, false);
  assert.deepEqual(layoutProgrammes([p(T0 + 2 * H, T0 + 3 * H, 'later')], view, 600), []);
});

test('coverage, gaps and the clip estimate count only what is recorded', () => {
  const ranges = [
    { from: T0, to: T0 + 600_000 },
    { from: T0 + 900_000, to: T0 + 1_800_000 },
  ];
  // 5 minutes into the first range to 5 minutes into the second: 5 + 5 minutes recorded, one gap.
  const span = { from: T0 + 300_000, to: T0 + 1_200_000 };
  assert.equal(gapsIn(ranges, span), 1);
  assert.equal(gapsIn(ranges, { from: T0, to: T0 + 500_000 }), 0);
  const est = estimateClip(ranges, span, 15_000_000, 1500); // 10 kB per second
  assert.equal(est.durationS, 900);
  assert.equal(est.recordedS, 600);
  assert.equal(est.gaps, 1);
  assert.equal(est.bytes, 6_000_000);
  // An empty archive has no size to estimate from.
  assert.equal(estimateClip([], span, 0, 0).bytes, 0);
  assert.equal(estimateClip(ranges, { from: T0 + 7 * H, to: T0 + 8 * H }, 15_000_000, 1500).recordedS, 0);
});

test('a click plays where something is recorded, and moves out of a hole to the next recording', () => {
  const ranges = [
    { from: T0 + H, to: T0 + 2 * H },
    { from: T0 + 3 * H, to: T0 + 4 * H },
  ];
  assert.deepEqual(playableAt(T0 + 1.5 * H, ranges), { ms: T0 + 1.5 * H, moved: null });
  assert.deepEqual(playableAt(T0 + 2.5 * H, ranges), { ms: T0 + 3 * H, moved: 'hole' });
  assert.deepEqual(playableAt(T0, ranges), { ms: T0 + H, moved: 'before' });
  assert.equal(playableAt(T0 + 5 * H, ranges), null);
  assert.equal(playableAt(T0, []), null);
});

test('arrow keys step by a plain number of seconds that fits the window', () => {
  assert.equal(keyStep({ from: T0, to: T0 + H }, false), 30_000); // 3600 / 120 = 30 s
  assert.equal(keyStep({ from: T0, to: T0 + H }, true), 300_000);
  assert.equal(keyStep({ from: T0, to: T0 + 24 * H }, false), 900_000); // 720 s: the first plain number from it up is 15 min
});

test('ticks fall on round local times; a larger window gets larger steps', () => {
  const hour = ticks({ from: T0 + 7 * 60_000, to: T0 + H + 7 * 60_000 }, 12, utc);
  assert.ok(hour.length >= 2 && hour.length <= 12, `got ${hour.length}`);
  for (const t of hour) assert.equal(t.ms % 60_000, 0);
  assert.equal(hour[0].label, '12:10');
  // A day at 90 px a tick over 900 px: ticks every 3 hours or so, labelled HH:MM, midnight as a date.
  const day = ticks({ from: Date.UTC(2026, 10, 30, 6), to: Date.UTC(2026, 11, 1, 6) }, 8, utc);
  assert.ok(day.every((t) => t.ms % (3 * H) === 0 || t.ms % (6 * H) === 0 || t.ms % (2 * H) === 0 || t.ms % H === 0));
  const midnight = day.find((t) => t.major);
  assert.equal(midnight?.label, '1 Dec');
  // Weeks: whole days.
  const week = ticks({ from: Date.UTC(2026, 10, 28), to: Date.UTC(2026, 11, 5) }, 8, utc);
  assert.ok(week.length >= 3);
  assert.ok(week.every((t) => t.major && t.ms % (24 * H) === 0));
  assert.equal(week[0].label, 'Sat 28 Nov');
});

test('ticks follow the zone: the same moment, shifted by the offset', () => {
  const view = { from: Date.UTC(2026, 10, 30, 10, 0, 0), to: Date.UTC(2026, 10, 30, 11, 0, 0) };
  const plus1 = ticks(view, 6, () => 60);
  // 10:00 UTC is 11:00 local at UTC+1.
  assert.equal(plus1[0].label, '11:00');
  assert.equal(plus1[0].ms, view.from);
  const half = ticks({ from: view.from + 1, to: view.to }, 6, () => 330); // UTC+5:30
  assert.ok(half.every((t) => (t.ms + 330 * 60_000) % 600_000 === 0));
});

test('times for the hover text are in UTC', () => {
  assert.equal(utcText(T0 + 5000), '2026-11-30 12:00:05 UTC');
});

test('clip addresses and the formats of the export', () => {
  const r = clipRange(T0 + 400, T0 + 90_100);
  assert.deepEqual(r, { fromS: T0 / 1000, durationS: 91 });
  assert.equal(clipRange(T0, T0).durationS, 1);
  assert.equal(vodPath('news', 1796040000, 3600), '/dvr/news/index-1796040000-3600.m3u8');
  assert.equal(eventPath('a b', 5), '/dvr/a%20b/index-5-now.m3u8');
  assert.equal(CLIP_FORMATS.length, 1, 'TS only until MP4 export lands (the select is hidden while there is one format)');
  assert.equal(CLIP_FORMATS[0].path('news', 1796040000, 30), '/dvr/news/archive-1796040000-30.ts');
});
