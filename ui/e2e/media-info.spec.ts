// The Input and Output media info panels of the stream Overview, and the header facts next to the
// status (picture class, bit rate in and out, archive depth). The first tests read the real
// answer of `GET /streams/{id}/media` for the streams of the test server (an H.264 and an MPEG-2
// file); the last ones feed the page a broadcast-like answer (MPEG-2, two AC-3 tracks, DVB
// subtitles, a transcoded output with renditions) to check the lines, the colours of the kinds
// and the narrow layout. GAMMITY_E2E_SHOTS=<dir> also writes screenshots there.
import { expect, test, type Page } from '@playwright/test';
import { login } from './helpers';

const SHOTS = process.env.GAMMITY_E2E_SHOTS;

const input = (page: Page) => page.getByRole('region', { name: 'Input media info' });
const output = (page: Page) => page.getByRole('region', { name: 'Output media info' });
const drawer = (page: Page) => page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });

test('both panels list the tracks of the stream with their selector ids', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  // The fixture: H.264 160x90 at 25 Hz and mono AAC at 48 kHz, the same on both sides.
  for (const side of [input(page), output(page)]) {
    await expect(side.getByRole('button', { name: /^v1 h264 160x90 25 fps progressive/ })).toBeVisible({ timeout: 30_000 });
    await expect(side.getByRole('button', { name: /^a1 aac mono 48 kHz/ })).toBeVisible();
  }
  await expect(input(page)).toContainText('Input main');
  // The picture class is in the header beside the status.
  await expect(page.locator('[data-picture-class]')).toHaveText('SD');
  await expect(page.getByRole('status').filter({ hasText: /On air/ })).toBeVisible();
  // Bit rate out and in.
  await expect(page.locator('.statusline')).toContainText(/\d.* out/);
  await expect(page.locator('.statusline')).toContainText(/\d.* in\b/);
});

test('a click on a track opens its details with the selectors to copy', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  await output(page).getByRole('button', { name: /^a1 / }).click({ timeout: 30_000 });
  await expect(drawer(page)).toBeVisible();
  await expect(drawer(page)).toContainText('Output media info');
  await expect(drawer(page)).toContainText('Sample rate');
  await expect(drawer(page).getByLabel('Copy selector a1')).toBeVisible();
  await expect(drawer(page).getByRole('textbox', { name: 'selector a1' })).toHaveValue('?tracks=a1');
  await expect(drawer(page).getByRole('textbox', { name: 'SRT stream id for a1' })).toHaveValue('#!::r=demo,tracks=a1');
  await drawer(page).getByRole('button', { name: 'Done' }).click();
  await expect(drawer(page)).toBeHidden();
});

test('a stream that records shows how far back the archive reaches', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/second');
  await expect(input(page).getByRole('button', { name: /^v1 mpeg2 video \d+x\d+/ })).toBeVisible({ timeout: 30_000 });
  await expect(output(page).getByRole('button', { name: /^a1 mp2/ })).toBeVisible();
  await expect(page.locator('.statusline').getByRole('link', { name: /^DVR \d+ (min|hours?|days?|months?)/ })).toBeVisible({ timeout: 45_000 });
  // A stream without an archive has no such fact.
  await page.goto('/#/streams/demo');
  await expect(page.locator('.statusline')).toBeVisible();
  await expect(page.locator('.statusline').getByRole('link', { name: /^DVR/ })).toHaveCount(0);
});

const broadcast = {
  stream: 'demo',
  running: true,
  input: {
    input: 'main',
    program: 1,
    tracks: [
      { id: 'v1', kind: 'video', codec: 'mpeg2video', pid: 2671, bitrate_bps: 3_900_000, width: 1024, height: 576, fps: 25, progressive: false },
      { id: 'a1', kind: 'audio', codec: 'ac3', pid: 2672, bitrate_bps: 128_000, language: 'fra', channels: 2, sample_rate: 48000 },
      { id: 'a2', kind: 'audio', codec: 'ac3', pid: 2673, bitrate_bps: 384_000, language: 'eng', channels: 6, sample_rate: 48000 },
      { id: 'l1', kind: 'subtitle', codec: 'subtitle', pid: 2677, bitrate_bps: 12_000, language: 'fra' },
    ],
  },
  output: {
    program: 1,
    tracks: [
      { id: 'v1', kind: 'video', codec: 'h264', pid: 256, source_pid: 2671, bitrate_bps: 4_057_000, width: 1280, height: 720, fps: 25, progressive: true, profile: 'Main', level: '4.1', pix_fmt: 'yuv420p', gop: 50 },
      { id: 'a1', kind: 'audio', codec: 'aac', pid: 257, source_pid: 2672, bitrate_bps: 130_000, language: 'fra', channels: 2, sample_rate: 48000 },
      { id: 'a2', kind: 'audio', codec: 'aac', pid: 258, source_pid: 2673, bitrate_bps: 130_000, language: 'eng', channels: 2, sample_rate: 48000 },
      { id: 'l1', kind: 'subtitle', codec: 'subtitle', pid: 259, source_pid: 2677, bitrate_bps: 12_000, language: 'fra' },
    ],
    renditions: [
      { id: 'hd', primary: true, bitrate_bps: 4_364_000, video: { id: 'v1', kind: 'video', codec: 'h264', pid: 256, bitrate_bps: 4_057_000, width: 1280, height: 720 } },
      { id: 'sd', primary: false, bitrate_bps: 900_000, video: { id: 'v1', kind: 'video', codec: 'h264', pid: 256, bitrate_bps: 800_000, width: 640, height: 360 } },
    ],
  },
};

async function feed(page: Page) {
  await page.route('**/api/v1/streams/demo/media', (route) => route.fulfill({ json: { ok: true, data: broadcast, revision: 'test' } }));
}

test('a transcoded broadcast stream: lines per kind, the PID that moved and the renditions', async ({ page }) => {
  await feed(page);
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  const v = input(page).getByRole('button', { name: /^v1 mpeg2 video 1024x576 25 fps interlaced/ });
  await expect(v).toBeVisible({ timeout: 30_000 });
  await expect(input(page).getByRole('button', { name: /^a1 ac3 stereo 48 kHz fra/ })).toBeVisible();
  await expect(input(page).getByRole('button', { name: /^a2 ac3 5\.1 48 kHz eng/ })).toBeVisible();
  await expect(input(page).getByRole('button', { name: /^l1 subtitle fra/ })).toBeVisible();
  await expect(output(page).getByRole('button', { name: /^v1 h264 1280x720 25 fps progressive/ })).toBeVisible();
  await expect(output(page).getByRole('button', { name: /pid 256 \(was 2671\)/ })).toBeVisible();
  // The kinds carry their own colour and the id letter says it as well.
  await expect(v).toHaveAttribute('data-kind', 'video');
  const audioColour = await input(page).locator('[data-kind="audio"]').first().evaluate((e) => getComputedStyle(e).borderLeftColor);
  const videoColour = await v.evaluate((e) => getComputedStyle(e).borderLeftColor);
  const subtitleColour = await input(page).locator('[data-kind="subtitle"]').evaluate((e) => getComputedStyle(e).borderLeftColor);
  expect(new Set([audioColour, videoColour, subtitleColour]).size).toBe(3);
  // The other rendition is one compact line; the primary one is the output itself.
  await expect(output(page).locator('[data-rendition="sd"]')).toHaveText('sd 640x360 800 kbit/s');
  await expect(output(page).locator('[data-rendition="hd"]')).toHaveCount(0);
  await expect(output(page)).toContainText('Rendition hd');
  await expect(page.locator('[data-picture-class]')).toHaveText('HD');
  await page.mouse.move(0, 0);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/media-info-overview.png` });
  if (SHOTS) await page.getByRole('region', { name: 'Media info', exact: true }).screenshot({ path: `${SHOTS}/stream-media-info.png` });

  // Details of an input track and of an output track.
  await input(page).getByRole('button', { name: /^a2 / }).click();
  await expect(drawer(page)).toContainText('Input media info');
  await expect(drawer(page)).toContainText('5.1 (6)');
  await expect(drawer(page).getByRole('textbox', { name: 'selector a2' })).toHaveValue('?tracks=a2');
  await drawer(page).getByRole('button', { name: 'Done' }).click();
  await output(page).getByRole('button', { name: /^v1 / }).click();
  await expect(drawer(page)).toContainText('Main, level 4.1');
  await expect(drawer(page)).toContainText('PID at the input');
  await expect(drawer(page)).toContainText('2671');
  if (SHOTS) await drawer(page).screenshot({ path: `${SHOTS}/media-info-track.png` });
});

test('on a narrow screen the panels stack', async ({ page }) => {
  await feed(page);
  await page.setViewportSize({ width: 390, height: 900 });
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  await expect(input(page).getByRole('button', { name: /^v1 / })).toBeVisible({ timeout: 30_000 });
  const a = await input(page).boundingBox();
  const b = await output(page).boundingBox();
  expect(a && b && b.y >= a.y + a.height - 1).toBe(true);
  // Nothing scrolls sideways.
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/media-info-narrow.png`, fullPage: true });
});
