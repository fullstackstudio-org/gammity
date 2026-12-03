// PIDs of the fed answer are chosen not to collide with the live analyzer rows of the test streams, whose bit rate
// replaces the polled one.
// The Input and Output columns of the media block on the stream Overview, and the header facts next to the
// status (picture class, bit rate in and out, archive depth). The first tests read the real
// answer of `GET /streams/{id}/media` for the streams of the test server (an H.264 and an MPEG-2
// file); the last ones feed the page a broadcast-like answer (MPEG-2, two AC-3 tracks, DVB
// subtitles, a transcoded output with renditions) to check the rows, the dropped and added
// tracks and the narrow layout. GAMMITY_E2E_SHOTS=<dir> also writes screenshots there.
import { expect, test, type Locator, type Page } from '@playwright/test';
import { login } from './helpers';

const SHOTS = process.env.GAMMITY_E2E_SHOTS;

const input = (page: Page) => page.getByRole('region', { name: 'Input media info' });
const output = (page: Page) => page.getByRole('region', { name: 'Output media info' });
const line = (side: Locator, kind: string) => side.locator(`[data-kind="${kind}"]`);
const drawer = (page: Page) => page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });

test('input and output list the tracks of the stream, side by side', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  // The fixture: H.264 160x90 at 25 Hz and mono AAC at 48 kHz, the same on both sides.
  for (const side of [input(page), output(page)]) {
    await expect(line(side, 'video')).toContainText('h264 · 160×90 · 25p', { timeout: 30_000 });
    await expect(line(side, 'audio')).toContainText('aac · Mono · 48 kHz');
  }
  await expect(input(page)).toContainText('main');
  await expect(output(page)).toContainText('after processing');
  // The picture class is in the header beside the status.
  await expect(page.locator('[data-picture-class]')).toHaveText('SD');
  await expect(page.getByRole('status').filter({ hasText: /On air/ })).toBeVisible();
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
  await expect(drawer(page).getByRole('button', { name: 'Copy Query for a1' })).toBeVisible();
  await expect(drawer(page).getByText('?tracks=a1', { exact: true })).toBeVisible();
  await expect(drawer(page).getByText('#!::r=demo,tracks=a1', { exact: true })).toBeVisible();
  await drawer(page).getByRole('button', { name: 'Done' }).click();
  await expect(drawer(page)).toBeHidden();
});

test('a stream that records shows how far back the archive reaches', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/second');
  await expect(line(input(page), 'video')).toContainText('mpeg2 video', { timeout: 30_000 });
  await expect(line(output(page), 'audio')).toContainText('mp2');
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
      { id: 'v1', kind: 'video', codec: 'h264', pid: 3256, source_pid: 2671, bitrate_bps: 4_057_000, width: 1280, height: 720, fps: 25, progressive: true, profile: 'Main', level: '4.1', pix_fmt: 'yuv420p', gop: 50 },
      { id: 'a1', kind: 'audio', codec: 'aac', pid: 3257, source_pid: 2672, bitrate_bps: 130_000, language: 'fra', channels: 2, sample_rate: 48000 },
      { id: 'a2', kind: 'audio', codec: 'aac', pid: 3258, source_pid: 2673, bitrate_bps: 130_000, language: 'eng', channels: 2, sample_rate: 48000 },
      { id: 'l1', kind: 'subtitle', codec: 'subtitle', pid: 3259, source_pid: 2677, bitrate_bps: 12_000, language: 'fra' },
    ],
    renditions: [
      { id: 'hd', primary: true, bitrate_bps: 4_364_000, video: { id: 'v1', kind: 'video', codec: 'h264', pid: 3256, bitrate_bps: 4_057_000, width: 1280, height: 720 } },
      { id: 'sd', primary: false, bitrate_bps: 900_000, video: { id: 'v1', kind: 'video', codec: 'h264', pid: 3256, bitrate_bps: 800_000, width: 640, height: 360 } },
    ],
  },
};

async function feed(page: Page) {
  await page.route('**/api/v1/streams/demo/media', (route) => route.fulfill({ json: { ok: true, data: broadcast, revision: 'test' } }));
}

test('a transcoded broadcast stream: one line per track on each side, the PID that moved and the renditions', async ({ page }) => {
  await feed(page);
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  const vi = line(input(page), 'video');
  await expect(vi).toBeVisible({ timeout: 30_000 });
  await expect(input(page)).toContainText('main, program 1');
  await expect(output(page)).toContainText('Rendition hd');
  await expect(vi).toContainText('mpeg2 video · 1024×576 · 25i');
  await expect(vi).toContainText('3,900 kbit/s');
  await expect(vi).toContainText('2671');
  const ai = line(input(page), 'audio');
  await expect(ai).toHaveCount(2);
  await expect(ai.nth(0)).toContainText('Audio 1');
  await expect(ai.nth(0)).toContainText('ac3 · Stereo · 48 kHz · French (fra)');
  await expect(ai.nth(1)).toContainText('ac3 · 5.1 · 48 kHz · English (eng)');
  await expect(line(input(page), 'subtitle')).toContainText('Subtitles');
  // The output shows its own format and the PID after remapping.
  const vo = line(output(page), 'video');
  await expect(vo).toContainText('h264 · 1280×720 · 25p');
  await expect(vo).toContainText('4,057 kbit/s');
  await expect(vo).toContainText('3256');
  await expect(line(output(page), 'audio').nth(1)).toContainText('aac · Stereo · 48 kHz · English (eng)');
  // Video, audio and subtitles have their own tone on the kind word and the PID; no bar on the line.
  const tones = await Promise.all(['video', 'audio', 'subtitle'].map((k) => line(input(page), k).first().locator('.what').evaluate((e) => getComputedStyle(e).color)));
  expect(new Set(tones).size).toBe(3);
  expect(await line(input(page), 'video').locator('.pid').evaluate((e) => getComputedStyle(e).color)).toBe(tones[0]);
  expect(await vo.evaluate((e) => getComputedStyle(e).borderLeftWidth)).toBe('0px');
  // The other rendition is one compact line; the primary one is the output itself.
  await expect(output(page).locator('[data-rendition="sd"]')).toHaveText('sd 640x360 800 kbit/s');
  await expect(output(page).locator('[data-rendition="hd"]')).toHaveCount(0);
  await expect(page.locator('[data-picture-class]')).toHaveText('HD');
  await page.mouse.move(0, 0);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/media-info-overview.png` });
  if (SHOTS) await page.getByRole('region', { name: 'Media info', exact: true }).screenshot({ path: `${SHOTS}/stream-media-info.png` });

  // Details of an input track and of an output track.
  await input(page).getByRole('button', { name: /^a2 / }).click();
  await expect(drawer(page)).toContainText('Input media info');
  await expect(drawer(page)).toContainText('5.1 (6)');
  await expect(drawer(page).getByText('?tracks=a2', { exact: true })).toBeVisible();
  await drawer(page).getByRole('button', { name: 'Done' }).click();
  await output(page).getByRole('button', { name: /^v1 / }).click();
  await expect(drawer(page)).toContainText('Main, level 4.1');
  await expect(drawer(page)).toContainText('PID at the input');
  await expect(drawer(page)).toContainText('2671');
  if (SHOTS) await drawer(page).screenshot({ path: `${SHOTS}/media-info-track.png` });
});

test('a track that processing drops is missing on the output side', async ({ page }) => {
  const changed = structuredClone(broadcast);
  changed.output.tracks = changed.output.tracks.filter((t) => t.id !== 'a2');
  await page.route('**/api/v1/streams/demo/media', (route) => route.fulfill({ json: { ok: true, data: changed, revision: 'test' } }));
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  await expect(line(input(page), 'audio')).toHaveCount(2, { timeout: 30_000 });
  await expect(line(output(page), 'audio')).toHaveCount(1);
  await expect(output(page)).not.toContainText('English');
});

test('a video track that carries 0 kbit/s is the one thing that is coloured', async ({ page }) => {
  const changed = structuredClone(broadcast);
  changed.output.tracks[0].bitrate_bps = 0;
  await page.route('**/api/v1/streams/demo/media', (route) => route.fulfill({ json: { ok: true, data: changed, revision: 'test' } }));
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  await expect(line(output(page), 'video').locator('.bad')).toHaveText('0 kbit/s', { timeout: 30_000 });
  await expect(line(input(page), 'video').locator('.bad')).toHaveCount(0);
});

test('on a narrow screen the columns stack', async ({ page }) => {
  await feed(page);
  await page.setViewportSize({ width: 390, height: 900 });
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  await expect(line(input(page), 'video')).toBeVisible({ timeout: 30_000 });
  const a = await input(page).boundingBox();
  const b = await output(page).boundingBox();
  expect(a && b && b.y >= a.y + a.height - 1).toBe(true);
  // Nothing scrolls sideways.
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/media-info-narrow.png`, fullPage: true });
});
