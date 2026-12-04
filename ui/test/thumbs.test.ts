// The hover picture of the archive timeline: the debounce, the cancelling of requests the pointer
// has left, the silence after a failure, and where the picture sits.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createThumbLoader, thumbLeft, THUMB_WIDTH, type ThumbImage } from '../src/lib/thumbs.ts';

/** A clock and timers that only move when the test says so. */
function rig(opts: { delay?: number; pause?: number } = {}) {
  let t = 1000;
  const timers = new Map<number, { at: number; fn: () => void }>();
  let nextId = 1;
  const images: (ThumbImage & { aborted: boolean; requested: string[] })[] = [];
  const shown: ({ sec: number; src: string } | null)[] = [];
  const loader = createThumbLoader({
    url: (sec) => `/dvr/news/${sec}-preview.jpg`,
    show: (s) => shown.push(s),
    make: () => {
      const img = {
        onload: null as (() => void) | null,
        onerror: null as (() => void) | null,
        aborted: false,
        requested: [] as string[],
        _src: '',
        get src() {
          return this._src;
        },
        set src(v: string) {
          if (v === '') this.aborted = true;
          else this.requested.push(v);
          this._src = v;
        },
      };
      images.push(img);
      return img;
    },
    delay: opts.delay ?? 100,
    pause: opts.pause ?? 10_000,
    setTimer: (fn, ms) => {
      const id = nextId++;
      timers.set(id, { at: t + ms, fn });
      return id;
    },
    clearTimer: (id) => {
      timers.delete(id as number);
    },
    now: () => t,
  });
  const advance = (ms: number) => {
    t += ms;
    for (const [id, timer] of [...timers]) {
      if (timer.at <= t) {
        timers.delete(id);
        timer.fn();
      }
    }
  };
  return { loader, images, shown, advance, timers: () => timers.size };
}

test('nothing is asked for until the pointer has rested', () => {
  const r = rig();
  r.loader.want(5000);
  assert.equal(r.images.length, 0);
  r.advance(99);
  assert.equal(r.images.length, 0);
  r.advance(1);
  assert.equal(r.images.length, 1);
  assert.deepEqual(r.images[0].requested, ['/dvr/news/5000-preview.jpg']);
});

test('a pointer that keeps moving asks for the last second only', () => {
  const r = rig();
  for (let sec = 100; sec < 110; sec++) {
    r.loader.want(sec);
    r.advance(40);
  }
  assert.equal(r.images.length, 0);
  r.advance(100);
  assert.equal(r.images.length, 1);
  assert.deepEqual(r.images[0].requested, ['/dvr/news/109-preview.jpg']);
});

test('a request that is overtaken is aborted and its picture never shown', () => {
  const r = rig();
  r.loader.want(100);
  r.advance(100);
  const first = r.images[0];
  r.loader.want(200);
  assert.equal(first.aborted, true);
  assert.equal(first.onload, null);
  r.advance(100);
  const second = r.images[1];
  // The late answer of the first one changes nothing; the second one shows.
  first.onload?.();
  assert.deepEqual(r.shown, []);
  second.onload?.();
  assert.deepEqual(r.shown, [{ sec: 200, src: '/dvr/news/200-preview.jpg' }]);
});

test('leaving the timeline cancels what is pending and draws nothing', () => {
  const r = rig();
  r.loader.want(100);
  r.loader.want(null);
  assert.equal(r.timers(), 0);
  assert.deepEqual(r.shown, [null]);
  assert.equal(r.images.length, 0);
  // While a request runs, leaving aborts it too.
  r.loader.want(100);
  r.advance(100);
  const img = r.images[0];
  r.loader.want(null);
  assert.equal(img.aborted, true);
  img.onload?.();
  assert.deepEqual(r.shown, [null, null]);
});

test('asking again for the second that is already wanted does nothing', () => {
  const r = rig();
  r.loader.want(100);
  r.loader.want(100);
  r.advance(100);
  r.loader.want(100);
  r.advance(500);
  assert.equal(r.images.length, 1);
});

test('a failure draws nothing and pauses the asking', () => {
  const r = rig({ pause: 10_000 });
  r.loader.want(100);
  r.advance(100);
  r.images[0].onerror?.();
  assert.deepEqual(r.shown, [null]);
  // Within the pause nothing is asked, however the pointer moves.
  r.loader.want(200);
  r.advance(100);
  r.loader.want(300);
  r.advance(100);
  assert.equal(r.images.length, 1);
  // After it, the next rest asks again.
  r.advance(10_000);
  r.loader.want(400);
  r.advance(100);
  assert.equal(r.images.length, 2);
  assert.deepEqual(r.images[1].requested, ['/dvr/news/400-preview.jpg']);
});

test('destroy cancels the timer and the request', () => {
  const r = rig();
  r.loader.want(100);
  r.advance(100);
  const img = r.images[0];
  r.loader.want(200);
  r.loader.destroy();
  assert.equal(r.timers(), 0);
  assert.equal(img.aborted, true);
});

test('the picture is centred on the pointer and stays inside the surface', () => {
  assert.equal(thumbLeft(500, 900), 500 - THUMB_WIDTH / 2);
  assert.equal(thumbLeft(10, 900), 0);
  assert.equal(thumbLeft(895, 900), 900 - THUMB_WIDTH);
  // A surface narrower than the picture: it sits at the left edge.
  assert.equal(thumbLeft(50, 100), 0);
});
