// The Transcoders pages against a mocked transcoder API (the real server of the e2e run has no
// transcoders and no ffmpeg probe result worth relying on): the ladder helper's change plan in the
// review dialog, and the live change of a burned-in text.
import { expect, test, type Page } from '@playwright/test';

const PASSWORD = 'e2e-password-1';

const STATUS = {
  id: 'news',
  source: 'demo',
  enabled: true,
  state: 'running',
  reason: null,
  since_ms: Date.now() - 60_000,
  pid: 1234,
  started_ms: Date.now() - 60_000,
  restarts: 1,
  retry_at_ms: null,
  progress: { frame: 100, fps: 25, speed: 1.01, bitrate_kbps: 2000, drop_frames: 0, dup_frames: 0, at_ms: Date.now() },
  renditions: [{ id: '720p', subscribers: 1, chunks: 1, bytes: 1000, dropped_bytes: 0, last_output_ms: Date.now(), encoder: 'libx264', notes: [] }],
  stats: { starts: 1, failures: 0, stdin_stalls: 0, output_stalls: 0, input_chunks: 1, input_bytes: 1, input_lagged: 0, input_dropped: 0, panics: 0, timeline_jumps: 0 },
  command: ['-i', 'pipe:0'],
  notes: [],
  hw: 'none',
  device: null,
  split_device: null,
  decoder: 'software',
  sw_hops: [],
  log: [{ at_ms: Date.now(), text: 'a warning from ffmpeg' }],
};

const CAPS = {
  probed_at_ms: Date.now(),
  took_ms: 10,
  ffmpeg: { path: '/usr/bin/ffmpeg', version: '8.0' },
  encoders: [{ name: 'libx264', kind: 'video', description: 'H.264' }],
  decoders: [],
  filters: [],
  hwaccels: [],
  devices: [],
  tests: [{ device: 'cpu', family: 'software', codec: 'h264', encoder: 'libx264', ok: true, took_ms: 5 }],
  device_tests: [],
  av1_ts: { status: 'untested' },
  gpus: [],
  separate_streams: { offered: true, setting: true },
};

async function login(page: Page) {
  await page.goto('/');
  await page.getByLabel('User name').fill('admin');
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

async function mock(page: Page, burnCalls: { url: string; body: unknown }[]) {
  const json = (data: unknown) => ({ contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'x' }) });
  await page.route('**/api/v1/transcoders', (r) => r.fulfill(json([STATUS])));
  await page.route('**/api/v1/transcoding/capabilities', (r) => r.fulfill(json(CAPS)));
  await page.route('**/api/v1/transcoders/news/burn', (r) => r.fulfill(json([{ name: 'lower', text: 'NEWS LIVE', changed: false }])));
  await page.route('**/api/v1/transcoders/news/burn/lower', (r) => {
    burnCalls.push({ url: r.request().url(), body: r.request().postDataJSON() });
    return r.fulfill(json({ name: 'lower', text: 'x' }));
  });
}

test('the helper for separate rendition streams shows its change plan in the review dialog', async ({ page }) => {
  await mock(page, []);
  await login(page);
  await page.goto('/#/transcoders');
  await expect(page.getByRole('table', { name: 'Transcoded streams' })).toBeVisible();
  await page.getByRole('button', { name: 'New transcoded stream', exact: true }).click();
  const dialog = page.getByRole('dialog');
  // The second way is chosen on purpose and says what it creates.
  await dialog.getByRole('radio', { name: /Create separate rendition streams/ }).check();
  await expect(dialog.getByRole('note')).toContainText('This creates new streams (one per rendition), separate from the source stream.');
  await dialog.getByRole('checkbox', { name: /^demo\s/ }).check();
  await dialog.getByRole('checkbox', { name: /1080p/ }).uncheck();
  await dialog.getByRole('checkbox', { name: /480p/ }).uncheck();
  await dialog.getByRole('button', { name: 'Add to changes and review' }).click();

  const review = page.getByRole('dialog');
  const diff = review.getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('"transcoders"');
  await expect(diff).toContainText('demo_720p');
  await expect(diff).toContainText('demo_360p');
  await expect(diff).toContainText('"variants"');
  await expect(diff).toContainText('"type": "transcode"');
  // Nothing is written before the confirmation: leave the dialog and discard.
  await review.getByRole('button', { name: 'Back to editing' }).click();
  await expect(page.getByText(/unsaved change/)).toBeVisible();
});

test('a burned-in text changes live with one PUT', async ({ page }) => {
  const calls: { url: string; body: unknown }[] = [];
  await mock(page, calls);
  await login(page);
  await page.goto('/#/transcoders/news/overlays');
  const field = page.getByLabel('lower');
  await field.fill('BREAKING NEWS');
  await page.getByRole('button', { name: 'Apply now' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls[0].url).toContain('/transcoders/news/burn/lower');
  expect(calls[0].body).toEqual({ text: 'BREAKING NEWS' });
});
