// Copying one track type and the custom ffmpeg options on the transcoder settings page, against
// the real server with a transcoder added to the config it returns (the e2e config has none):
// the Video and Audio choices (Transcode or Copy from source) hide the encoder fields, a ladder
// that copies everything gets a hint, and the Advanced group holds the encoder options and the
// custom arguments with their messages. Nothing is saved: the review dialog shows the change.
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
  restarts: 0,
  retry_at_ms: null,
  progress: null,
  renditions: [{ id: 'r1', subscribers: 0, chunks: 0, bytes: 0, dropped_bytes: 0, last_output_ms: null, encoder: 'libx264', notes: [] }],
  stats: { starts: 1, failures: 0, stdin_stalls: 0, output_stalls: 0, input_chunks: 0, input_bytes: 0, input_lagged: 0, input_dropped: 0, panics: 0, timeline_jumps: 0 },
  command: ['-i', 'pipe:0', '-map', '[v0]', '-c:v', 'libx264', '-bf:v', '0'],
  notes: [],
  hw: 'none',
  device: null,
  split_device: null,
  decoder: 'software',
  sw_hops: [],
  log: [],
};

const CAPS = {
  probed_at_ms: Date.now(),
  took_ms: 10,
  ffmpeg: { path: '/usr/bin/ffmpeg', version: '8.0' },
  encoders: [
    { name: 'libx264', kind: 'video', description: 'H.264' },
    { name: 'aac', kind: 'audio', description: 'AAC' },
  ],
  decoders: [],
  filters: [],
  hwaccels: [],
  devices: [],
  tests: [{ device: 'cpu', family: 'software', codec: 'h264', encoder: 'libx264', ok: true, took_ms: 5 }],
  device_tests: [],
  av1_ts: { status: 'untested' },
  gpus: [],
};

async function login(page: Page) {
  await page.goto('/');
  await page.getByLabel('User name').fill('admin');
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

async function mock(page: Page) {
  const json = (data: unknown) => ({ contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'x' }) });
  await page.route('**/api/v1/transcoders', (r) => r.fulfill(json([STATUS])));
  await page.route('**/api/v1/transcoding/capabilities', (r) => r.fulfill(json(CAPS)));
  // The config the server returns, with a transcoder of one H.264 rendition added.
  await page.route('**/api/v1/config', async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const response = await route.fetch();
    const body = await response.json();
    body.data.config.transcoders = [{ id: 'news', source: 'demo', renditions: [{ id: 'r1', video: { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 } }] }];
    return route.fulfill({ response, json: body });
  });
}

test('copying video or audio hides the encoder fields and a ladder that copies everything is flagged', async ({ page }) => {
  await mock(page);
  await login(page);
  await page.goto('/#/transcoders/news/settings');
  // The tracks are one table; a track opens its editor in a drawer.
  const tracks = page.getByRole('table', { name: 'Tracks' });
  const drawer = page.getByRole('dialog');
  const openVideo = async () => {
    await tracks.getByRole('button', { name: 'Edit r1' }).click();
    await expect(drawer.getByRole('heading', { name: 'Video track' })).toBeVisible();
  };
  // "More options" remembers open or closed (per browser), and says how many settings are set.
  const openMore = async () => {
    const more = drawer.getByRole('button', { name: /^More options/ });
    if ((await more.getAttribute('aria-expanded')) !== 'true') await more.click();
    await expect(more).toHaveAttribute('aria-expanded', 'true');
  };
  const closeDrawer = async () => {
    await drawer.getByRole('button', { name: 'Done' }).click();
    await expect(drawer).toHaveCount(0);
  };
  await openVideo();
  await openMore();
  const video = drawer.getByRole('radiogroup', { name: 'What happens to the video' });
  const audio = drawer.getByRole('radiogroup', { name: 'Audio of this track' });

  // Encode is the start: the encoder fields are there.
  await expect(video.getByRole('radio', { name: /^Encode/ })).toBeChecked();
  await expect(drawer.getByLabel('Codec', { exact: true })).toBeVisible();
  await expect(drawer.getByLabel('Bit rate', { exact: true })).toBeVisible();

  // Video copied: no encoder fields, and the audio still follows the default (AAC), so something is transcoded.
  await video.getByRole('radio', { name: /^Copy from source/ }).check();
  await expect(video.getByRole('radio', { name: /^Copy from source/ })).toBeChecked();
  await expect(drawer.getByLabel('Codec', { exact: true })).toHaveCount(0);
  await expect(drawer.getByLabel('Bit rate', { exact: true })).toHaveCount(0);
  await expect(page.getByText('nothing is transcoded')).toHaveCount(0);
  await expect(tracks.locator('tr[data-track="video"]').getByText('Copy', { exact: true })).toBeVisible();

  // Audio copied too: nothing is transcoded, and the page says so.
  await audio.getByRole('radio', { name: 'Copy from source' }).click();
  await expect(drawer.getByLabel('Audio codec')).toHaveCount(0);
  await closeDrawer();
  await expect(page.getByRole('status').filter({ hasText: 'nothing is transcoded' })).toBeVisible();

  // Audio transcoded again (video-only copy): the hint is gone and the audio fields are back.
  await openVideo();
  await openMore();
  await audio.getByRole('radio', { name: 'Transcode' }).click();
  await expect(page.getByText('nothing is transcoded')).toHaveCount(0);
  await expect(drawer.getByLabel('Audio codec')).toBeVisible();

  // Back to a transcoded video with copied audio.
  await video.getByRole('radio', { name: /^Encode/ }).check();
  await audio.getByRole('radio', { name: 'Copy from source' }).click();
  await expect(drawer.getByLabel('Codec', { exact: true })).toBeVisible();
  await expect(drawer.getByLabel('Audio codec')).toHaveCount(0);
  await expect(page.getByText('nothing is transcoded')).toHaveCount(0);
  await closeDrawer();

  // The transcoder-wide audio (the "Audio" row of the table) has the same choices.
  await tracks.getByRole('button', { name: 'Edit the audio' }).click();
  const defaults = drawer.getByRole('radiogroup', { name: 'What happens to the audio' });
  await defaults.getByRole('radio', { name: /^Copy from source/ }).check();
  await expect(defaults.getByRole('radio', { name: /^Copy from source/ })).toBeChecked();
  await expect(tracks.locator('tr[data-track="audio"]').getByText('Copy', { exact: true })).toBeVisible();
  await closeDrawer();

  // The subtitles have the same kind of choice, under the Encoder section's More options.
  await page.getByText('More options', { exact: true }).last().click();
  // A segmented control: one button per choice.
  const subtitles = page.getByRole('group', { name: 'Teletext and DVB subtitles' });
  await subtitles.getByRole('button', { name: 'Remove' }).click();
  await expect(subtitles.getByRole('button', { name: 'Remove' })).toHaveAttribute('aria-pressed', 'true');
});

test('encoder options and custom arguments sit under Advanced with their messages', async ({ page }) => {
  await mock(page);
  await login(page);
  await page.goto('/#/transcoders/news/settings');
  // The video track opens in a drawer; the encoder options are under its More options.
  await page.getByRole('table', { name: 'Tracks' }).getByRole('button', { name: 'Edit r1' }).click();
  const card = page.getByRole('dialog');
  await card.getByRole('button', { name: /^More options/ }).click();

  // Closed to begin with: nothing is set.
  const advanced = card.getByRole('button', { name: 'Advanced' });
  await expect(advanced).toHaveAttribute('aria-expanded', 'false');
  await advanced.click();
  await expect(advanced).toHaveAttribute('aria-expanded', 'true');

  // An encoder option: the allowed pattern is in the help text, a refused one says why.
  await expect(card.getByText('lowercase letters, digits, _ and -')).toBeVisible();
  await card.getByRole('button', { name: 'Add an option' }).click();
  await card.getByLabel('Option name').fill('vstats');
  await card.getByLabel('Option value').fill('x');
  await expect(card.getByText('"vstats" is not allowed')).toBeVisible();
  await card.getByLabel('Option name').fill('x264-params');
  await card.getByLabel('Option value').fill('a=b');
  await expect(card.getByText('not in the allowed set of x264-params keys')).toBeVisible();
  await card.getByLabel('Option name').fill('tune');
  await card.getByLabel('Option value').fill('zerolatency');
  await expect(card.getByText('is not allowed')).toHaveCount(0);
  await card.getByLabel('Option value').fill('/etc/passwd');
  await expect(card.getByText('Values are 1 to 64 characters').nth(1)).toBeVisible();
  await card.getByLabel('Option value').fill('zerolatency');

  // Custom arguments: the warning is always there, a refused option names itself.
  await expect(card.getByRole('note')).toContainText('Wrong arguments can stop the transcoder');
  await card.getByRole('button', { name: 'Add an argument' }).click();
  await card.getByLabel('Option', { exact: true }).fill('vf');
  await card.getByLabel('Value', { exact: true }).fill('scale=1:1');
  // An option typed without its dash gets one.
  await card.getByLabel('Value', { exact: true }).blur();
  await expect(card.getByLabel('Option', { exact: true })).toHaveValue('-vf');
  await expect(card.getByText('"-vf" is not allowed')).toBeVisible();
  // Only the allow-list passes: a file key and a key gammity owns are refused with the reason.
  await card.getByLabel('Option', { exact: true }).fill('-x264-params');
  await card.getByLabel('Value', { exact: true }).fill('stats=run.log');
  await expect(card.getByText('not in the allowed set of x264-params keys')).toBeVisible();
  await card.getByLabel('Value', { exact: true }).fill('keyint=50');
  await expect(card.getByText('must not set `keyint`')).toBeVisible();
  await card.getByLabel('Value', { exact: true }).fill('ref=3:bframes=0');
  await expect(card.getByText('is not allowed')).toHaveCount(0);
  await expect(card.getByText('not in the allowed set')).toHaveCount(0);
  await expect(card.getByText('must not set')).toHaveCount(0);
  // The allowed options are listed.
  await card.getByText('Allowed options').click();
  await expect(card.locator('.allowed').first()).toContainText('-x264-params');

  // The change reaches the review as separate list items and a map (the drawer is closed first).
  await card.getByRole('button', { name: 'Done' }).click();
  await page.getByRole('button', { name: 'Review and save' }).click();
  const diff = page.getByRole('dialog').getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('"tune": "zerolatency"');
  await expect(diff).toContainText('"extra_args"');
  await expect(diff).toContainText('"-x264-params"');
  await expect(diff).toContainText('"ref=3:bframes=0"');
  await page.getByRole('dialog').getByRole('button', { name: 'Back to editing' }).click();

  // The command of the running transcoder, with the arguments scoped, is in the overview.
  await page.goto('/#/transcoders/news');
  await page.getByRole('button', { name: /Counters and command/ }).click();
  await expect(page.locator('pre.cmd')).toContainText('-bf:v 0');
});
