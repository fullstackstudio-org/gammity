// The Transcoding tab of a stream (task 13.13b.6) against a mocked transcoding API: the e2e server
// has no ffmpeg result worth relying on and no stream that is transcoded, so the stored stream, the
// worker and its renditions come from routes of this file (and the WebSocket is filtered where it
// would overwrite them). Nothing is saved: the review dialog shows what saving would write.
import { expect, test, type APIRequestContext, type Page } from './test';
import { PORT } from './worker';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const PASSWORD = 'e2e-password-1';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..');
const port = PORT;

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
  gpus: [{ id: 'nvidia:0', vendor: 'nvidia', name: 'Test GPU', enabled: true, degraded: false, max_sessions: 3, max_sessions_configured: true, sessions: 1, decode_sessions: 0, encode_sessions: 1, memory_reserved_mb: 0, faults: 0, transcoders: [] }],
  separate_streams: { offered: false, setting: false },
};

const worker = (state: string, extra: Record<string, unknown> = {}) => ({
  id: 'demo~transcode',
  kind: 'inline',
  stream: 'demo',
  source: 'demo~source',
  enabled: true,
  state,
  reason: null,
  since_ms: Date.now() - 60_000,
  pid: 4321,
  started_ms: Date.now() - 60_000,
  restarts: 0,
  retry_at_ms: null,
  progress: { frame: 100, fps: 25, speed: 1, bitrate_kbps: 3000, drop_frames: 0, dup_frames: 0, at_ms: Date.now() },
  renditions: [],
  stats: { starts: 1, failures: 0, stdin_stalls: 0, output_stalls: 0, input_chunks: 1, input_bytes: 1, input_lagged: 0, input_dropped: 0, panics: 0, timeline_jumps: 0 },
  command: ['-i', 'pipe:0', '-c:v', 'libx264'],
  notes: [],
  hw: 'none',
  device: null,
  split_device: null,
  decoder: 'software',
  sw_hops: [],
  log: [{ at_ms: Date.now(), text: 'a line from ffmpeg' }],
  ...extra,
});

const rendition = (id: string, extra: Record<string, unknown> = {}) => ({
  id,
  stream: id === 'hd' ? 'demo' : `demo~${id}`,
  primary: id === 'hd',
  state: 'onair',
  encoder: 'libx264',
  hw: 'none',
  device: null,
  fps: 25,
  speed: 1,
  bitrate_kbps: 2000,
  readers: 1,
  sessions: 0,
  notes: [],
  last_error: null,
  ...extra,
});

const STORED = {
  renditions: [
    { id: 'hd', video: { codec: 'h264', height: 1080, bitrate_kbps: 5000 } },
    { id: 'sd', video: { codec: 'h264', height: 576, bitrate_kbps: 1500 } },
    { id: 'ld', video: { codec: 'h264', height: 360, bitrate_kbps: 800 } },
  ],
};

const json = (data: unknown, revision = 'x') => ({ contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision }) });
const notTranscoded = { status: 404, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'not_transcoded', message: 'stream demo has no transcode section' } }) };

async function login(page: Page) {
  await page.goto('/');
  await page.getByLabel('User name').fill('admin');
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

/** The capability probe and the transcoder list are the same for every test. */
async function mockProbe(page: Page, workers: unknown[] = []) {
  await page.route('**/api/v1/transcoders', (r) => r.fulfill(json(workers)));
  await page.route('**/api/v1/transcoding/capabilities', (r) => r.fulfill(json(CAPS)));
}

/** The stream as it is stored: the real one with a transcode section added. */
async function mockStoredTranscode(page: Page, section: Record<string, unknown> = STORED) {
  await page.route(/\/api\/v1\/streams\/demo$/, async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const real = await route.fetch();
    const body = (await real.json()) as { data: Record<string, unknown> };
    body.data.transcode = section;
    return route.fulfill({ response: real, json: body });
  });
}

/** Changes what the server says over the WebSocket; `null` drops a message. */
async function filterSocket(page: Page, patch: (m: Record<string, any>) => Record<string, any> | null) { // eslint-disable-line @typescript-eslint/no-explicit-any
  await page.routeWebSocket(/\/api\/v1\/ws/, (ws) => {
    const server = ws.connectToServer();
    server.onMessage((m) => {
      try {
        const out = patch(JSON.parse(String(m)));
        if (out !== null) ws.send(JSON.stringify(out));
      } catch {
        ws.send(m);
      }
    });
    ws.onMessage((m) => server.send(m));
  });
}

test('switch it on with the ladder preset and read the review before anything is written', async ({ page }) => {
  await mockProbe(page);
  await page.route('**/api/v1/streams/demo/transcode', (r) => r.fulfill(notTranscoded));
  await login(page);
  await page.goto('/#/streams/demo/transcoding');

  await expect(page.getByRole('heading', { name: 'Transcoding', exact: true })).toBeVisible();
  // The tab says what transcoding does to this stream before anything is chosen.
  await expect(page.getByText("Transcoding replaces what viewers get on this stream's outputs.")).toBeVisible();
  await expect(page.getByText('keeps its id and its play URLs')).toBeVisible();
  const sw = page.getByRole('switch', { name: 'Transcode this stream' });
  await expect(sw).toHaveAttribute('aria-checked', 'false');
  // The tab no longer shows a capacity notice of the node; the switch and the presets are what it offers.
  await expect(page.getByRole('region', { name: 'Capacity of this node' })).toHaveCount(0);
  await expect(page.getByRole('radio', { name: 'Adaptive ladder' })).toBeVisible();

  await page.getByRole('radio', { name: 'Adaptive ladder' }).click();
  await page.getByRole('checkbox', { name: /480p/ }).uncheck();
  await sw.click();

  await expect(page.getByRole('switch', { name: 'Transcode this stream' })).toHaveAttribute('aria-checked', 'true');
  // The ladder is in the form: one video track row per rendition in the Tracks table, ids generated.
  const tracks = page.getByRole('table', { name: 'Tracks' });
  await expect(tracks.locator('tr[data-track="video"]')).toHaveCount(3);
  await expect(tracks).toContainText('carried by the stream');
  // The defaults of the key settings are written in, so a later update cannot change them.
  await expect(page.getByText(/unsaved change/)).toBeVisible();

  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const review = page.getByRole('dialog');
  const diff = review.getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('"transcode"');
  await expect(diff).toContainText('"1080p"');
  await expect(diff).toContainText('"360p"');
  await expect(diff).not.toContainText('"480p"');
  await expect(diff).toContainText('"hw": "auto"');
  await expect(diff).toContainText('"gop_s": 2');
  // The review explains the one restart and that the addresses stay.
  const note = review.getByTestId('transcode-note');
  await expect(note).toContainText('restarts the stream once');
  await expect(note).toContainText('keeps its id and its play URLs');
  await review.getByRole('button', { name: 'Back to editing' }).click();
  await expect(page.getByText(/unsaved change/)).toBeVisible();
});

test('an output is bound to a rendition and to the source, and its address is shown', async ({ page }) => {
  await mockProbe(page);
  await page.route('**/api/v1/streams/demo/transcode', (r) => r.fulfill(notTranscoded));
  await login(page);
  await page.goto('/#/streams/demo/transcoding');
  await page.getByRole('radio', { name: 'Adaptive ladder' }).click();
  await page.getByRole('switch', { name: 'Transcode this stream' }).click();

  await page.goto('/#/streams/demo/outputs');
  await page.getByRole('button', { name: 'Edit output ts' }).click();
  const drawer = page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });
  const select = drawer.getByLabel('Rendition');
  // Not set: the first rendition, at the address the stream always had.
  await expect(select).toHaveValue('');
  await expect(drawer.getByText('same as without transcoding')).toBeVisible();
  await expect(drawer.locator('code.url')).toHaveText(/\/play\/demo$/);

  await select.selectOption('720p');
  await expect(drawer.locator('code.url')).toHaveText(/\/play\/demo~720p$/);
  await expect(drawer.getByText('Carries this rendition only.')).toBeVisible();

  await select.selectOption('source');
  await expect(drawer.locator('code.url')).toHaveText(/\/play\/demo~source$/);
  await expect(drawer.getByText('before transcoding')).toBeVisible();
  await drawer.getByRole('button', { name: 'Done' }).click();

  // The list says what the output carries.
  await expect(page.getByRole('button', { name: 'Edit output ts' })).toContainText('source, not transcoded');

  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByRole('dialog').getByRole('group', { name: 'Changes' })).toContainText('"rendition": "source"');
});

test('the state table shows running, slow and failed renditions', async ({ page }) => {
  await mockProbe(page, [worker('running')]);
  await mockStoredTranscode(page);
  await page.route('**/api/v1/streams/demo/transcode', (r) =>
    r.fulfill(
      json({
        kind: 'inline',
        stream: 'demo',
        transcoder: worker('running', { progress: { frame: 1, fps: 25, speed: 0.9, bitrate_kbps: 3000, drop_frames: 0, dup_frames: 0, at_ms: Date.now() } }),
        renditions: [
          rendition('hd'),
          rendition('sd', { speed: 0.9, fps: 22.5 }),
          rendition('ld', { state: 'error', encoder: null, hw: null, speed: null, fps: null, bitrate_kbps: 0, last_error: 'the encoder stopped' }),
        ],
      }),
    ),
  );
  await login(page);
  await page.goto('/#/streams/demo/transcoding');

  // The figures strip: state, where it runs (GPU name from the probe, else Software), speed and restarts.
  const strip = page.getByLabel('State of the transcoder');
  await expect(strip).toContainText('Running');
  await expect(strip).toContainText('Software');
  await expect(strip.locator('[data-slow="true"]')).toHaveText('0.90×');
  await expect(strip).toContainText('Restarts');
  const table = page.getByRole('table', { name: 'Renditions' });
  await expect(table.locator('tr[data-rendition="hd"]')).toContainText('On air');
  await expect(table.locator('tr[data-rendition="hd"]')).toContainText('x264');
  await expect(table.locator('tr[data-rendition="hd"]')).toContainText('H.264 · 1080p · 5 Mbit/s');
  // Below 0.95 the speed is flagged; at real time it is not.
  await expect(table.locator('tr[data-rendition="sd"] td[data-slow="true"]')).toHaveText('0.90×');
  await expect(table.locator('tr[data-rendition="hd"] td[data-slow="true"]')).toHaveCount(0);
  await expect(table.locator('tr[data-rendition="ld"]')).toContainText('No picture');
  await expect(table.locator('tr[data-rendition="ld"]')).toContainText('the encoder stopped');
  // The command and the last lines of ffmpeg are behind a disclosure.
  await page.getByRole('button', { name: /Worker details/ }).click();
  await expect(page.getByText('ffmpeg -i pipe:0 -c:v libx264')).toBeVisible();
  await expect(page.getByText('a line from ffmpeg')).toBeVisible();
});

test('a queued worker says why it waits', async ({ page }) => {
  await mockProbe(page, [worker('queued')]);
  await mockStoredTranscode(page);
  await page.route('**/api/v1/streams/demo/transcode', (r) =>
    r.fulfill(
      json({
        kind: 'inline',
        stream: 'demo',
        transcoder: worker('queued', { reason: 'all 8 process slots are in use', progress: null }),
        renditions: [rendition('hd', { state: 'idle', encoder: null, speed: null, fps: null, bitrate_kbps: 0 })],
      }),
    ),
  );
  await login(page);
  await page.goto('/#/streams/demo/transcoding');
  const wait = page.getByRole('status').filter({ hasText: 'Waiting for capacity.' });
  await expect(wait).toContainText('all 8 process slots are in use');
  await expect(page.getByText('Queued', { exact: true })).toBeVisible();
});

test('a track opens in a drawer: copy or encode, a size preset, the bit rate in Mbit/s', async ({ page }) => {
  await mockProbe(page);
  await mockStoredTranscode(page);
  await page.route('**/api/v1/streams/demo/transcode', (r) => r.fulfill(notTranscoded));
  await login(page);
  await page.goto('/#/streams/demo/transcoding');

  // The tracks are one table: the kind word, where it comes from and what it becomes.
  const tracks = page.getByRole('table', { name: 'Tracks' });
  await expect(tracks.locator('tr[data-track="video"]')).toHaveCount(3);
  await expect(tracks.locator('tr[data-track="video"]').first()).toContainText('H.264 · 1080p · 5 Mbit/s');
  await expect(tracks.locator('tr[data-track="audio"]')).toContainText('AAC · 128 kbit/s');
  await expect(page.getByRole('button', { name: 'Add video track' })).toBeVisible();

  await tracks.getByRole('button', { name: 'Edit sd' }).click();
  const drawer = page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });
  await expect(drawer.getByRole('heading', { name: 'Video track' })).toBeVisible();
  await expect(drawer.getByText('H.264 · 576p · 1.5 Mbit/s').first()).toBeVisible();

  // Copy hides the encoder fields; Encode brings them back.
  const video = drawer.getByRole('radiogroup', { name: 'What happens to the video' });
  await video.getByRole('radio', { name: /^Copy from source/ }).check();
  await expect(drawer.getByLabel('Picture size', { exact: true })).toHaveCount(0);
  await video.getByRole('radio', { name: /^Encode/ }).check();
  await expect(drawer.getByLabel('Picture size', { exact: true })).toBeVisible();

  // A preset sets width and height; the bit rate is typed in Mbit/s and stored in kbit/s.
  await drawer.getByLabel('Picture size', { exact: true }).selectOption('480p');
  await drawer.getByLabel('Bit rate', { exact: true }).fill('1.2');
  await drawer.getByRole('button', { name: 'Done' }).click();
  await expect(tracks).toContainText('H.264 · 854×480 · 1.2 Mbit/s');

  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const diff = page.getByRole('dialog').getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('"bitrate_kbps": 1200');
  await expect(diff).toContainText('"width": 854');
  await page.getByRole('dialog').getByRole('button', { name: 'Back to editing' }).click();
});

test('where it runs lists the GPUs of this node and software', async ({ page }) => {
  await page.route('**/api/v1/transcoders', (r) => r.fulfill(json([])));
  await page.route('**/api/v1/transcoding/capabilities', (r) =>
    r.fulfill(
      json({
        ...CAPS,
        devices: [{ id: 'nvidia:0', index: 0, name: 'NVIDIA GeForce GTX 1080 Ti', vendor: 'nvidia', source: 'nvidia-smi' }],
        tests: [...CAPS.tests, { device: 'nvidia:0', family: 'nvenc', codec: 'h264', encoder: 'h264_nvenc', ok: true, took_ms: 5 }],
      }),
    ),
  );
  await mockStoredTranscode(page);
  await page.route('**/api/v1/streams/demo/transcode', (r) => r.fulfill(notTranscoded));
  await login(page);
  await page.goto('/#/streams/demo/transcoding');
  const where = page.getByLabel('Runs on');
  await expect(where).toBeVisible();
  await where.selectOption('nvenc');
  await expect(page.getByLabel('GPU', { exact: true })).toContainText('GPU 0 · NVIDIA GeForce GTX 1080 Ti');
  await where.selectOption('none');
  await expect(page.getByLabel('GPU', { exact: true })).toHaveCount(0);
});

test('the analysis selector switches the part that is asked for', async ({ page }) => {
  await mockProbe(page);
  await mockStoredTranscode(page);
  await page.route('**/api/v1/streams/demo/transcode', (r) => r.fulfill(notTranscoded));
  // The parts of the stream are in its status; the WebSocket would send the status without them.
  await page.route(/\/api\/v1\/streams\/demo\/status$/, async (route) => {
    const real = await route.fetch();
    const body = (await real.json()) as { data: Record<string, unknown> };
    body.data.parts = [
      { id: 'demo', role: 'rendition', rendition: 'hd', primary: true, state: 'onair', bitrate_kbps: 5000, sessions: 0 },
      { id: 'demo~source', role: 'source', state: 'onair', bitrate_kbps: 4000, sessions: 0 },
      { id: 'demo~sd', role: 'rendition', rendition: 'sd', primary: false, state: 'onair', bitrate_kbps: 1500, sessions: 0 },
    ];
    return route.fulfill({ response: real, json: body });
  });
  await filterSocket(page, (m) => (m.type === 'stream.detail' ? null : m));
  const asked: string[] = [];
  const analyzer = { bitrate_bps: 1_000_000, packets: 10, cc_errors: 0, onair: true, pcr_discontinuities: 0, pcr_jitter_us: 0, pcr_repetition_errors: 0, pes_length_errors: 0, pes_start_errors: 0, pids: [], scrambled: false, sync_errors: 0, tei_errors: 0 };
  await page.route(/\/api\/v1\/streams\/demo\/pids/, (r) => {
    asked.push(r.request().url());
    return r.fulfill(json({ stream: 'demo', analyzer }));
  });
  await page.route(/\/api\/v1\/streams\/demo\/psi/, (r) => r.fulfill(json({ stream: 'demo', tree: null })));

  await login(page);
  await page.goto('/#/streams/demo/analysis');
  const group = page.getByRole('group', { name: 'Analyzer source' });
  await expect(group.getByRole('button')).toHaveText(['Input (raw) main', 'Before transcoding', 'After transcoding: hd', 'After transcoding: sd']);

  await group.getByRole('button', { name: 'Before transcoding' }).click();
  await expect.poll(() => asked.some((u) => u.includes('part=source'))).toBe(true);
  await group.getByRole('button', { name: 'After transcoding: sd' }).click();
  await expect.poll(() => asked.some((u) => u.includes('part=sd'))).toBe(true);
  // The first rendition is the stream's own analyzer: no part is asked for.
  const before = asked.length;
  await group.getByRole('button', { name: 'After transcoding: hd' }).click();
  await page.waitForTimeout(2500);
  expect(asked.length).toBe(before);
});

test('the stream list shows one row with a badge and the state of the transcoder', async ({ page }) => {
  await mockProbe(page);
  const badge = { state: 'running', renditions: 3, hw: 'none', speed: 1, fps: 25 };
  await filterSocket(page, (m) => {
    if (m.type === 'streams.snapshot') m.streams = m.streams.map((r: any) => (r.id === 'demo' ? { ...r, transcode: badge } : r)); // eslint-disable-line @typescript-eslint/no-explicit-any
    if (m.type === 'streams.update') m.changed = m.changed.map((r: any) => (r.id === 'demo' ? { ...r, transcode: badge } : r)); // eslint-disable-line @typescript-eslint/no-explicit-any
    return m;
  });
  await login(page);
  await page.goto('/#/streams');
  // The stream keeps one row (other specs may have renamed it, so it is found by its badge).
  const tag = page.getByRole('link', { name: /Transcoded · 3 renditions/ });
  await expect(tag).toHaveCount(1);
  await expect(tag).toBeVisible();
  await expect(tag).toHaveAttribute('href', '#/streams/demo/transcoding');
  await expect(page.getByRole('row').filter({ has: tag })).toHaveCount(1);
});

// What a plain switch-on writes must pass the server's own validation: the id is not a reserved one
// and something is transcoded. Real streams, saved with the review dialog on and off.
async function admin(playwright: { request: { newContext: (o: { baseURL: string }) => Promise<APIRequestContext> } }) {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const reply = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await reply.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const rev = async () => ((await (await api.get('/api/v1/config')).json()) as { revision: string }).revision;
  return { api, csrf, rev };
}

const ON_IDS = ['tc-on-a', 'tc-on-b'];

async function setReview(api: APIRequestContext, csrf: string, review: boolean) {
  const got = (await (await api.get('/api/v1/config')).json()) as { data: { config: { ui?: Record<string, unknown> } }; revision: string };
  got.data.config.ui = { ...(got.data.config.ui ?? {}), review_changes: review };
  const put = await api.put('/api/v1/config', { data: got.data.config, headers: { 'X-CSRF-Token': csrf, 'If-Match': got.revision } });
  expect(put.ok(), await put.text()).toBe(true);
}

test.describe('the plain switch-on saves', () => {
  test.beforeAll(async ({ playwright, gammity }, testInfo) => {
    await gammity.forFile(testInfo.file);
    const { api, csrf, rev } = await admin(playwright);
    for (const id of ON_IDS) {
      const data = {
        id,
        name: `Transcode ${id}`,
        inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true }],
        outputs: [{ type: 'http_ts', id: 'ts' }],
      };
      const reply = await api.post('/api/v1/streams', { data, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
      expect(reply.ok(), await reply.text()).toBe(true);
    }
    await api.dispose();
  });
  test.afterAll(async ({ playwright }) => {
    const { api, csrf, rev } = await admin(playwright);
    await api.post('/api/v1/bulk/streams', { data: { action: 'delete', ids: ON_IDS }, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
    await setReview(api, csrf, true);
    await api.dispose();
  });

  for (const review of [true, false]) {
    test(`with the review dialog ${review ? 'on' : 'off'}`, async ({ page, playwright }) => {
      const id = review ? 'tc-on-a' : 'tc-on-b';
      const { api, csrf } = await admin(playwright);
      await setReview(api, csrf, review);
      await api.dispose();

      await login(page);
      await page.goto(`/#/streams/${id}/transcoding`);
      await page.getByRole('switch', { name: 'Transcode this stream' }).click();
      // The start is an encode, not a copy: nothing says "nothing is transcoded".
      const tracks = page.getByRole('table', { name: 'Tracks' });
      await expect(tracks.locator('tr[data-track="video"]')).toContainText('H.264');
      await expect(page.getByText('nothing is transcoded')).toHaveCount(0);

      await page.getByRole('button', { name: 'Save', exact: true }).click();
      // Without the review dialog a stream that is on air asks once to be restarted by the save.
      if (!review) await page.getByRole('button', { name: 'Save and restart' }).click();
      if (review) {
        const dialog = page.getByRole('dialog');
        await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('"h264"');
        await expect(dialog.getByRole('group', { name: 'Changes' })).not.toContainText('"source"');
        await dialog.getByRole('button', { name: /^Save/ }).last().click();
        await expect(dialog).toBeHidden({ timeout: 10_000 });
      }
      // Saved: no problem is shown and the change is no longer pending.
      await expect(page.getByText(/unsaved change/)).toHaveCount(0, { timeout: 10_000 });
      await expect(page.getByRole('switch', { name: 'Transcode this stream' })).toHaveAttribute('aria-checked', 'true');
      const stored = () => page.request.get(`/api/v1/streams/${id}`).then((r) => r.json() as Promise<{ data: { transcode?: { renditions: { id: string }[]; audio: { codec: string } } } }>);
      await expect.poll(async () => (await stored()).data.transcode?.renditions[0]?.id, { timeout: 10_000 }).toBe('h264');
      expect((await stored()).data.transcode?.audio.codec).toBe('copy');
    });
  }
});

test.describe('changing the codec of a track', () => {
  const ID = 'tc-codec';
  test.beforeAll(async ({ playwright, gammity }, testInfo) => {
    await gammity.forFile(testInfo.file);
    const { api, csrf, rev } = await admin(playwright);
    const data = {
      id: ID,
      name: 'Transcode codec',
      inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true }],
      outputs: [{ type: 'http_ts', id: 'ts' }],
    };
    const reply = await api.post('/api/v1/streams', { data, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
    expect(reply.ok(), await reply.text()).toBe(true);
    await setReview(api, csrf, false);
    await api.dispose();
  });
  test.afterAll(async ({ playwright }) => {
    const { api, csrf, rev } = await admin(playwright);
    await api.post('/api/v1/bulk/streams', { data: { action: 'delete', ids: [ID] }, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
    await setReview(api, csrf, true);
    await api.dispose();
  });

  test('MPEG-2 drops the H.264 profile and the plain switch-on still saves', async ({ page }) => {
    await login(page);
    await page.goto(`/#/streams/${ID}/transcoding`);
    await page.getByRole('switch', { name: 'Transcode this stream' }).click();
    const tracks = page.getByRole('table', { name: 'Tracks' });
    await tracks.getByRole('button', { name: 'Edit h264' }).click();
    const drawer = page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });
    // The bit rate is required with variable rate control, and prefilled.
    await expect(drawer.getByLabel('Bit rate', { exact: true })).not.toHaveValue('');
    await drawer.getByLabel('Codec', { exact: true }).selectOption('mpeg2');
    await drawer.getByRole('button', { name: 'Done' }).click();
    await expect(tracks.locator('tr[data-track="video"]')).toContainText('MPEG-2');
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.getByRole('button', { name: 'Save and restart' }).click();
    await expect(page.getByText(/unsaved change/)).toHaveCount(0, { timeout: 10_000 });
    const stored = () => page.request.get(`/api/v1/streams/${ID}`).then((r) => r.json() as Promise<{ data: { transcode?: { renditions: { video: Record<string, unknown> }[] } } }>);
    await expect.poll(async () => (await stored()).data.transcode?.renditions[0]?.video?.codec, { timeout: 10_000 }).toBe('mpeg2');
    const video = (await stored()).data.transcode?.renditions[0]?.video ?? {};
    expect(video.profile).toBeUndefined();
    expect(video.bitrate_kbps).toBeGreaterThan(0);
  });
});
