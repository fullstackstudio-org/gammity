// The archive on the DVR tab of a stream (task 10.6): the timeline with recorded ranges, holes and
// programmes, playing from a point or a programme, the keyboard, and the clip export. Most tests
// answer the archive API from a mock (a route per call) so the ranges, holes and programmes are
// known, and the playlist and clip requests are answered by the test; the last one runs against
// the real archive of the stream `second` (see e2e/serve.mjs) and plays it for real.

import { expect, test, type Page } from './test';

const PASSWORD = 'e2e-password-1';

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

const ok = (data: unknown) => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'e2e' }) });

const MIN = 60_000;

/**
 * The archive timeline once the page around it has stopped moving: the DVR settings above it have
 * rendered and its box (scrolled into view) stayed the same for 500 ms. Measure it only after this;
 * a box taken earlier can be off-screen by the time the pointer gets there.
 */
async function settledTimeline(page: Page) {
  const timeline = page.getByTestId('archive-timeline');
  await expect(page.getByText('Record this stream (DVR)', { exact: true })).toBeVisible();
  let last = '';
  let since = 0;
  await expect
    .poll(
      async () => {
        await timeline.scrollIntoViewIfNeeded();
        const key = JSON.stringify(await timeline.boundingBox());
        if (key !== last) {
          last = key;
          since = Date.now();
        }
        return Date.now() - since;
      },
      { intervals: [100], timeout: 15_000 },
    )
    .toBeGreaterThanOrEqual(500);
  return { timeline, box: (await timeline.boundingBox())! };
}

/** Two recordings with a hole of ten minutes between them, ending a minute ago, and a guide for the hour. */
function mockArchive(page: Page, now: number) {
  const ranges = [
    { from_ms: now - 50 * MIN, to_ms: now - 30 * MIN },
    { from_ms: now - 20 * MIN, to_ms: now - 1 * MIN },
  ];
  const seconds = 39 * 60;
  const info = {
    stream: 'second',
    configured: true,
    enabled: true,
    state: 'recording',
    ranges,
    from_ms: ranges[0].from_ms,
    to_ms: ranges[1].to_ms,
    bytes: seconds * 10_000, // 10 kB per second
    seconds,
    extents: 4,
    dropped_segments: 0,
    queue_depth: 0,
    retention_h: 1,
  };
  const startS = Math.floor((now - 45 * MIN) / 1000);
  const programmes = [
    {
      start: startS,
      stop: startS + 10 * 60,
      title: 'Morning news',
      recorded: 'full',
      recorded_s: 600,
      url: `/dvr/second/index-${startS}-600.m3u8`,
      clip_url: `/dvr/second/archive-${startS}-600.ts`,
    },
    // Runs through the hole.
    {
      start: startS + 10 * 60,
      stop: startS + 30 * 60,
      title: 'Documentary',
      recorded: 'partial',
      recorded_s: 600,
      url: `/dvr/second/index-${startS + 600}-1200.m3u8`,
      clip_url: `/dvr/second/archive-${startS + 600}-1200.ts`,
    },
  ];
  return page.route(/\/api\/v1\/streams\/second\/dvr(\/programmes)?(\?.*)?$/, async (route) => {
    if (route.request().method() !== 'GET') return route.fallback();
    if (route.request().url().includes('/programmes')) {
      return route.fulfill(ok({ stream: 'second', from: 0, to: 0, padding_s: 0, programmes }));
    }
    return route.fulfill(ok(info));
  }).then(() => ({ ranges, startS }));
}

/** An HLS playlist with one segment that is never fetched in a way that matters: the tests look at the requests. */
async function mockPlaylists(page: Page) {
  const asked: string[] = [];
  await page.route(/\/dvr\/second\/index-\d+-(now|\d+)\.m3u8/, (route) => {
    asked.push(new URL(route.request().url()).pathname);
    return route.fulfill({
      status: 200,
      contentType: 'application/vnd.apple.mpegurl',
      body: '#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n#EXTINF:2.0,\nseg-0.ts\n#EXT-X-ENDLIST\n',
    });
  });
  await page.route(/\/dvr\/second\/seg-0\.ts/, (route) => route.fulfill({ status: 404, body: 'none' }));
  return asked;
}

test('the DVR tab shows the recorded ranges, the hole between them and the programmes', async ({ page }) => {
  const now = Date.now();
  await mockArchive(page, now);
  await login(page, 'operator');
  await page.goto('/#/streams/second');
  await expect(page.getByRole('navigation', { name: 'Stream sections' }).getByRole('link', { name: 'DVR' })).toBeVisible();
  await page.getByRole('navigation', { name: 'Stream sections' }).getByRole('link', { name: 'DVR' }).click();
  await expect(page).toHaveURL(/#\/streams\/second\/dvr$/);

  const timeline = page.getByTestId('archive-timeline');
  await expect(timeline).toBeVisible();
  // 39 minutes recorded in two pieces: an hour window.
  await expect(timeline).toHaveAttribute('data-zoom', 'hour');
  await expect(page.getByTestId('timeline-range')).toHaveCount(2);
  await expect(page.getByTestId('timeline-hole')).toHaveCount(1);
  await expect(page.getByTestId('timeline-programme')).toHaveCount(2);
  await expect(page.getByTestId('timeline-programme').first()).toContainText('Morning news');
  // The first range sits left of the second, and the hole between them.
  const boxes = await page.getByTestId('timeline-range').evaluateAll((els) => els.map((e) => e.getBoundingClientRect().left));
  expect(boxes[0]).toBeLessThan(boxes[1]);
  // Zoom levels: the day window holds the same ranges, narrower.
  const before = await page.getByTestId('timeline-range').first().evaluate((e) => e.getBoundingClientRect().width);
  await page.getByRole('group', { name: 'Zoom' }).getByRole('button', { name: 'Day' }).click();
  await expect(timeline).toHaveAttribute('data-zoom', 'day');
  const after = await page.getByTestId('timeline-range').first().evaluate((e) => e.getBoundingClientRect().width);
  expect(after).toBeLessThan(before / 10);
  await page.getByRole('group', { name: 'Zoom' }).getByRole('button', { name: 'Hour' }).click();
  await expect(timeline).toHaveAttribute('data-zoom', 'hour');
  // The state and the empty player.
  await expect(page.locator('[data-dvr-state="recording"]')).toBeVisible();
  await expect(page.getByTestId('archive-player')).toContainText('Choose a moment');
});

test('clicking a recorded moment plays from there; a hole moves on to the next recording', async ({ page }) => {
  const now = Date.now();
  await mockArchive(page, now);
  const asked = await mockPlaylists(page);
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  const timeline = page.getByTestId('archive-timeline');
  await expect(page.getByTestId('timeline-range')).toHaveCount(2);

  // The page can move after a click (the player opens) and while the settings above render, so the
  // timeline is measured once it is settled, and the click is relative to it.
  const clickAt = async (minutesAgo: number) => {
    const { box } = await settledTimeline(page);
    // The window is an hour that ends 2 % after now (see ArchiveTimeline).
    const end = now + 0.02 * 3_600_000;
    const frac = (now - minutesAgo * MIN - (end - 3_600_000)) / 3_600_000;
    await timeline.click({ position: { x: frac * box.width, y: box.height - 15 } });
  };

  // 40 minutes ago is inside the first recording.
  await clickAt(40);
  await expect.poll(() => asked.length).toBeGreaterThan(0);
  expect(asked[0]).toMatch(/^\/dvr\/second\/index-\d+-now\.m3u8$/);
  const from = Number(asked[0].match(/index-(\d+)-now/)![1]);
  expect(Math.abs(from * 1000 - (now - 40 * MIN))).toBeLessThan(2 * MIN);
  await expect(page.locator('[data-testid="archive-player"] video')).toHaveAttribute('data-playlist', /index-\d+-now\.m3u8$/);
  await expect(page.getByTestId('archive-notice')).toHaveCount(0);

  // 25 minutes ago is in the hole: it plays from the start of the second recording, and says so.
  await clickAt(25);
  await expect(page.getByTestId('archive-notice')).toContainText('hole');
  await expect.poll(() => asked.length).toBeGreaterThan(1);
  const second = Number(asked[asked.length - 1].match(/index-(\d+)-now/)![1]);
  expect(Math.abs(second * 1000 - (now - 20 * MIN))).toBeLessThan(2 * MIN);
});

test('the timeline works from the keyboard: arrows move the cursor, Enter plays', async ({ page }) => {
  const now = Date.now();
  await mockArchive(page, now);
  const asked = await mockPlaylists(page);
  await login(page, 'observer');
  await page.goto('/#/streams/second/dvr');
  const timeline = page.getByTestId('archive-timeline');
  await expect(page.getByTestId('timeline-range')).toHaveCount(2);
  await timeline.focus();
  await expect(timeline).toHaveAttribute('aria-valuetext', 'no moment chosen');
  // Home goes to the oldest recording; the arrows move from there.
  await page.keyboard.press('Home');
  const start = Number(await timeline.getAttribute('aria-valuenow'));
  expect(Math.abs(start * 1000 - (now - 50 * MIN))).toBeLessThan(2 * MIN);
  await page.keyboard.press('ArrowRight');
  const step = Number(await timeline.getAttribute('aria-valuenow'));
  expect(step).toBeGreaterThan(start);
  await page.keyboard.press('Shift+ArrowRight');
  expect(Number(await timeline.getAttribute('aria-valuenow'))).toBeGreaterThan(step + 60);
  await page.keyboard.press('Enter');
  await expect.poll(() => asked.length).toBe(1);
  await expect(page.locator('[data-testid="archive-player"] video')).toHaveAttribute('data-playlist', /index-\d+-now\.m3u8$/);
  // I and O mark a clip; Escape clears it.
  await page.keyboard.press('i');
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('Shift+ArrowRight');
  await page.keyboard.press('o');
  await expect(page.getByTestId('timeline-selection')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.getByTestId('timeline-selection')).toHaveCount(0);
  // Observers play and download but get no address builder and no trimming.
  await expect(page.getByText('Catch-up addresses')).toHaveCount(0);
  await expect(page.getByText('Delete recordings')).toHaveCount(0);
});

test('a programme plays through its own playlist and fills the export with its range', async ({ page }) => {
  const now = Date.now();
  const { startS } = await mockArchive(page, now);
  const asked = await mockPlaylists(page);
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  await expect(page.getByTestId('timeline-programme')).toHaveCount(2);
  await expect(page.getByTestId('export-empty')).toBeVisible();

  await page.getByTestId('timeline-programme').first().click();
  await expect.poll(() => asked.length).toBe(1);
  expect(asked[0]).toBe(`/dvr/second/index-${startS}-600.m3u8`);
  const estimate = page.getByTestId('export-estimate');
  await expect(estimate).toContainText('Morning news');
  await expect(estimate).toContainText('10 min');
  // 10 minutes of a 39-minute archive of 10 kB per second: about 5.7 MB.
  await expect(estimate).toContainText(/about 5\.\d MB/);

  // The format select is hidden while TS is the only format.
  await expect(page.getByRole('combobox', { name: 'Clip format' })).toHaveCount(0);

  // The download asks for exactly that range.
  await page.route(/\/dvr\/second\/archive-\d+-\d+\.ts/, (route) =>
    route.fulfill({ status: 200, contentType: 'video/mp2t', headers: { 'content-disposition': `attachment; filename="second-${startS}-600.ts"` }, body: Buffer.alloc(188 * 4, 0x47) }),
  );
  const link = page.getByTestId('export-download');
  await expect(link).toHaveAttribute('href', new RegExp(`/dvr/second/archive-${startS}-600\\.ts$`));
  const [download] = await Promise.all([page.waitForEvent('download'), link.click()]);
  expect(download.suggestedFilename()).toBe(`second-${startS}-600.ts`);
  expect(new URL(download.url()).pathname).toBe(`/dvr/second/archive-${startS}-600.ts`);
});

test('a range marked by hand is exported with its own start and length, and warns about gaps', async ({ page }) => {
  const now = Date.now();
  await mockArchive(page, now);
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  await expect(page.getByTestId('timeline-range')).toHaveCount(2);

  // Shift+drag over the hole: 40 to 15 minutes ago, measured once the timeline has settled.
  const end = now + 0.02 * 3_600_000;
  const frac = (minutesAgo: number) => (now - minutesAgo * MIN - (end - 3_600_000)) / 3_600_000;
  const { box } = await settledTimeline(page);
  const x = (minutesAgo: number) => box.x + frac(minutesAgo) * box.width;
  const y = box.y + box.height - 15;
  await page.keyboard.down('Shift');
  await page.mouse.move(x(40), y);
  await page.mouse.down();
  await page.mouse.move(x(30), y, { steps: 4 });
  await page.mouse.move(x(15), y, { steps: 4 });
  await page.mouse.up();
  await page.keyboard.up('Shift');
  await expect(page.getByTestId('timeline-selection')).toBeVisible();
  const estimate = page.getByTestId('export-estimate');
  await expect(estimate).toContainText('1 gap');
  const href = await page.getByTestId('export-download').getAttribute('href');
  const m = href!.match(/archive-(\d+)-(\d+)\.ts$/)!;
  expect(Math.abs(Number(m[1]) * 1000 - (now - 40 * MIN))).toBeLessThan(MIN);
  expect(Math.abs(Number(m[2]) - 25 * 60)).toBeLessThan(90);
  // Typing the end moves it: 40 to 35 minutes ago is five minutes, inside one recording, no gap.
  const pad = (n: number) => String(n).padStart(2, '0');
  const local = (ms: number) => {
    const d = new Date(ms);
    // Chromium stores a datetime-local value without ":00" seconds, and fill() refuses a value that
    // does not read back the same, so whole minutes leave the seconds out.
    const secs = d.getSeconds() === 0 ? '' : `:${pad(d.getSeconds())}`;
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}${secs}`;
  };
  await page.getByLabel('Clip to').fill(local(now - 35 * MIN));
  await expect(estimate).not.toContainText('gap');
  const typed = (await page.getByTestId('export-download').getAttribute('href'))!.match(/archive-(\d+)-(\d+)\.ts$/)!;
  expect(Math.abs(Number(typed[2]) - 5 * 60)).toBeLessThan(90);
});

test('without an archive the tab says how to turn it on', async ({ page }) => {
  await login(page, 'operator');
  await page.goto('/#/streams/demo/dvr');
  await expect(page.getByText('This stream is not recorded.')).toBeVisible();
  await expect(page.getByRole('switch', { name: 'Record this stream (DVR)' })).not.toBeChecked();
  // Every stream has the tab: it holds the recording settings.
  await expect(page.getByRole('navigation', { name: 'Stream sections' }).getByRole('link', { name: 'DVR' })).toBeVisible();
});

test('against the real archive: ranges render and a click starts a playlist the server answers', async ({ page }) => {
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  await expect(page.getByTestId('timeline-range').first()).toBeVisible({ timeout: 40_000 });
  const timeline = page.getByTestId('archive-timeline');
  const [response] = await Promise.all([
    page.waitForResponse((r) => /\/dvr\/second\/index-\d+-now\.m3u8/.test(r.url())),
    // Keyboard: the newest recording, then Enter.
    (async () => {
      await timeline.focus();
      await page.keyboard.press('End');
      await page.keyboard.press('ArrowLeft');
      await page.keyboard.press('ArrowLeft');
      await page.keyboard.press('Enter');
    })(),
  ]);
  expect(response.status()).toBe(200);
  expect(await response.text()).toContain('#EXTM3U');
  await expect(page.locator('[data-testid="archive-player"] video')).toHaveAttribute('data-playlist', /index-\d+-now\.m3u8$/);
});

// ---- the picture that follows the pointer over the timeline ----

// A one-pixel picture. It is a PNG served as image/jpeg: browsers decode images by content.
const PIXEL = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==', 'base64');

/** The x and y (page pixels) of `minutesAgo` on the hour window of the timeline, in its track. */
async function trackPoint(page: Page, now: number, minutesAgo: number, settle = true) {
  // settle = false for a sweep that settled once before it: waiting at every step would rest the pointer.
  const box = settle ? (await settledTimeline(page)).box : (await page.getByTestId('archive-timeline').boundingBox())!;
  // The window is an hour that ends 2 % after now (see ArchiveTimeline).
  const end = now + 0.02 * 3_600_000;
  const frac = (now - minutesAgo * MIN - (end - 3_600_000)) / 3_600_000;
  return { x: box.x + frac * box.width, y: box.y + box.height - 15 };
}

test('hovering a recorded moment shows its picture, once the pointer rests', async ({ page }) => {
  const now = Date.now();
  await mockArchive(page, now);
  const asked: number[] = [];
  await page.route(/\/dvr\/second\/\d+-preview\.jpg/, (route) => {
    asked.push(Number(new URL(route.request().url()).pathname.match(/(\d+)-preview/)![1]));
    return route.fulfill({ status: 200, contentType: 'image/jpeg', body: PIXEL });
  });
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  await expect(page.getByTestId('timeline-range')).toHaveCount(2);

  // A pointer that sweeps over the first recording asks for the picture where it stops, not on the way.
  await settledTimeline(page);
  for (const minutes of [48, 46, 44, 42, 40, 38, 36, 34]) {
    const p = await trackPoint(page, now, minutes, false);
    await page.mouse.move(p.x, p.y);
  }
  await expect(page.getByTestId('timeline-thumb')).toBeVisible();
  expect(asked.length).toBeLessThanOrEqual(2);
  expect(Math.abs(asked[asked.length - 1] * 1000 - (now - 34 * MIN))).toBeLessThan(2 * MIN);
  // The picture is small and stays inside the timeline's width.
  const thumb = (await page.getByTestId('timeline-thumb').boundingBox())!;
  const timeline = (await page.getByTestId('archive-timeline').boundingBox())!;
  expect(thumb.width).toBeLessThan(200);
  expect(thumb.x).toBeGreaterThanOrEqual(timeline.x);
  expect(thumb.x + thumb.width).toBeLessThanOrEqual(timeline.x + timeline.width + 1);
  // Leaving the timeline takes it away.
  await page.mouse.move(5, 5);
  await expect(page.getByTestId('timeline-thumb')).toHaveCount(0);
});

test('a hole in the recording has no picture and asks for none', async ({ page }) => {
  const now = Date.now();
  await mockArchive(page, now);
  let asked = 0;
  await page.route(/\/dvr\/second\/\d+-preview\.jpg/, (route) => {
    asked++;
    return route.fulfill({ status: 200, contentType: 'image/jpeg', body: PIXEL });
  });
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  await expect(page.getByTestId('timeline-hole')).toHaveCount(1);
  // 25 minutes ago is in the hole.
  const p = await trackPoint(page, now, 25);
  await page.mouse.move(p.x, p.y);
  await page.waitForTimeout(500);
  await expect(page.getByTestId('timeline-thumb')).toHaveCount(0);
  expect(asked).toBe(0);
});

test('a picture the archive cannot make is simply left out', async ({ page }) => {
  const now = Date.now();
  await mockArchive(page, now);
  let asked = 0;
  // No ffmpeg on the server: the archive answers 503.
  await page.route(/\/dvr\/second\/\d+-preview\.jpg/, (route) => {
    asked++;
    return route.fulfill({ status: 503, contentType: 'text/plain', body: 'preview_unavailable: ffmpeg was not found\n' });
  });
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  await expect(page.getByTestId('timeline-range')).toHaveCount(2);
  const p = await trackPoint(page, now, 40);
  await page.mouse.move(p.x, p.y);
  await expect.poll(() => asked).toBe(1);
  await page.waitForTimeout(400);
  await expect(page.getByTestId('timeline-thumb')).toHaveCount(0);
  // The timeline still works: a click plays from there.
  await expect(page.getByTestId('archive-timeline')).toBeVisible();
  // It does not hammer the archive: more moves within the pause ask for nothing more.
  for (const minutes of [38, 36, 10]) {
    const q = await trackPoint(page, now, minutes, false);
    await page.mouse.move(q.x, q.y);
    await page.waitForTimeout(250);
  }
  expect(asked).toBe(1);
});

test('a request the pointer has left is cancelled', async ({ page }) => {
  const now = Date.now();
  await mockArchive(page, now);
  const asked: string[] = [];
  const held: (() => void)[] = [];
  // The first request is held back, the later ones are answered.
  await page.route(/\/dvr\/second\/\d+-preview\.jpg/, async (route) => {
    asked.push(new URL(route.request().url()).pathname);
    if (asked.length === 1) {
      await new Promise<void>((resolve) => held.push(resolve));
      return route.abort().catch(() => {});
    }
    return route.fulfill({ status: 200, contentType: 'image/jpeg', body: PIXEL });
  });
  const failed: string[] = [];
  page.on('requestfailed', (r) => failed.push(new URL(r.url()).pathname));
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  await expect(page.getByTestId('timeline-range')).toHaveCount(2);
  const a = await trackPoint(page, now, 45);
  await page.mouse.move(a.x, a.y);
  await expect.poll(() => asked.length).toBe(1);
  await expect(page.getByTestId('timeline-thumb')).toHaveCount(0);
  // The pointer moves on: the first request is dropped by the browser, and the new second is asked.
  const b = await trackPoint(page, now, 15);
  await page.mouse.move(b.x, b.y);
  await expect.poll(() => asked.length).toBe(2);
  await expect(page.getByTestId('timeline-thumb')).toBeVisible();
  await expect.poll(() => failed.includes(asked[0])).toBe(true);
  expect(asked[1]).not.toBe(asked[0]);
  held.forEach((release) => release());
});
