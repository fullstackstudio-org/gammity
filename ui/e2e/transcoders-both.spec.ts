// The Transcoders page for both models (task 13.13b.7) against a mocked transcoding API: the list
// with a Kind column and filters, the "Transcode streams" helper (the stream itself by default, the
// separate-streams model only where the server offers it), and the conversion between the two
// models, reviewed before anything is written. Nothing reaches the real config: the converter, the
// plan and the write are answered by routes of this file.
import { expect, test, type Page } from '@playwright/test';

const PASSWORD = 'e2e-password-1';
const SHOTS = process.env.GAMMITY_E2E_SHOTS;

const caps = (separate: { offered: boolean; setting: boolean; note?: string }) => ({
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
  separate_streams: separate,
});

const worker = (id: string, extra: Record<string, unknown> = {}) => ({
  id,
  kind: 'standalone',
  source: 'demo',
  enabled: true,
  state: 'running',
  reason: null,
  since_ms: Date.now() - 60_000,
  pid: 1234,
  started_ms: Date.now() - 60_000,
  restarts: 0,
  retry_at_ms: null,
  progress: { frame: 100, fps: 25, speed: 1, bitrate_kbps: 3000, drop_frames: 0, dup_frames: 0, at_ms: Date.now() },
  renditions: [{ id: 'hd', subscribers: 1, chunks: 1, bytes: 1000, dropped_bytes: 0, last_output_ms: Date.now(), encoder: 'libx264', notes: [] }],
  stats: { starts: 1, failures: 0, stdin_stalls: 0, output_stalls: 0, input_chunks: 1, input_bytes: 1, input_lagged: 0, input_dropped: 0, panics: 0, timeline_jumps: 0 },
  command: ['-i', 'pipe:0'],
  notes: [],
  hw: 'none',
  device: null,
  split_device: null,
  decoder: 'software',
  sw_hops: [],
  log: [],
  ...extra,
});

const INLINE = worker('news~transcode', { kind: 'inline', stream: 'news', source: 'news~source', hw: 'nvenc', device: 'nvidia:0', renditions: [{ id: 'hd', subscribers: 2, chunks: 1, bytes: 1, dropped_bytes: 0, encoder: 'h264_nvenc', notes: [] }, { id: 'sd', subscribers: 1, chunks: 1, bytes: 1, dropped_bytes: 0, encoder: 'h264_nvenc', notes: [] }] });
const OLD = worker('old', { state: 'failed', reason: 'ffmpeg exited' });
const IDLE = worker('sport~transcode', { kind: 'inline', stream: 'sport', source: 'sport~source', state: 'idle', renditions: [] });

const json = (data: unknown, revision = 'x') => ({ contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision }) });
const failure = { status: 404, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'unavailable', message: 'no plan' } }) };

async function login(page: Page) {
  await page.goto('/');
  await page.getByLabel('User name').fill('admin');
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

async function mockApi(page: Page, separate: { offered: boolean; setting: boolean; note?: string }, workers: unknown[] = [INLINE, OLD, IDLE]) {
  await page.route('**/api/v1/transcoders', (r) => r.fulfill(json(workers)));
  await page.route('**/api/v1/transcoding/capabilities', (r) => r.fulfill(json(caps(separate))));
}

/** The conversion routes of a test: the first answer, and one for when a blocker is confirmed. */
function proposal(extra: Record<string, unknown> = {}) {
  return {
    kind: 'inline',
    stream: 'demo',
    transcoder: 'old',
    applicable: true,
    config: { streams: [{ id: 'demo', transcode: { renditions: [{ id: 'hd' }] } }] },
    changes: [
      { path: 'streams[0].transcode', message: 'Stream demo gets the transcoding of transcoder old.' },
      { path: 'streams[1]', message: 'Stream demo_hd is removed; its HLS output moves to demo with the same address.' },
    ],
    blockers: [],
    notes: [{ code: 'ids_change', path: 'streams[1]', message: 'Sessions and metrics of demo_hd are now those of demo.' }],
    ...extra,
  };
}

test('both kinds are listed with a Kind column and the filters narrow the list', async ({ page }) => {
  await mockApi(page, { offered: true, setting: true });
  await login(page);
  await page.goto('/#/transcoders');
  const table = page.getByRole('table', { name: 'Transcoded streams' });
  await expect(table).toBeVisible();

  const news = table.locator('tr[data-id="news~transcode"]');
  const old = table.locator('tr[data-id="old"]');
  await expect(news).toContainText('Stream');
  await expect(news.locator('[data-model="stream"]')).toHaveText('Stream');
  await expect(old.locator('[data-model="separate"]')).toHaveText('Separate streams');
  // A stream's transcoder is named after the stream and opens its Transcoding tab.
  await expect(news.getByRole('link', { name: 'news', exact: true })).toHaveAttribute('href', '#/streams/news/transcoding');
  await expect(news.getByRole('link', { name: 'Open' })).toHaveAttribute('href', '#/streams/news/transcoding');
  await expect(old.getByRole('link', { name: 'old', exact: true })).toHaveAttribute('href', '#/transcoders/old');
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/transcoders-list.png` });

  const kind = page.getByRole('group', { name: 'Kind' });
  await kind.getByRole('button', { name: 'Stream', exact: true }).click();
  await expect(table.locator('tbody tr[data-id]')).toHaveCount(2);
  await expect(old).toHaveCount(0);
  await kind.getByRole('button', { name: 'Separate streams' }).click();
  await expect(table.locator('tbody tr[data-id]')).toHaveCount(1);
  await expect(old).toBeVisible();
  await kind.getByRole('button', { name: 'All' }).click();

  await page.getByLabel('State').selectOption('failed');
  await expect(table.locator('tbody tr[data-id]')).toHaveCount(1);
  await page.getByLabel('State').selectOption('');
  await page.getByLabel('GPU').selectOption('nvidia:0');
  await expect(table.locator('tbody tr[data-id]')).toHaveCount(1);
  await expect(news).toBeVisible();
  await page.getByLabel('GPU').selectOption('none');
  await expect(table.locator('tbody tr[data-id]')).toHaveCount(2);
  await page.getByRole('button', { name: 'Clear filters' }).click();
  await expect(table.locator('tbody tr[data-id]')).toHaveCount(3);
});

test('Transcode streams writes the stream itself by default and hides the separate model while it is off', async ({ page }) => {
  await mockApi(page, { offered: false, setting: false });
  await login(page);
  await page.goto('/#/transcoders');
  await expect(page.getByRole('table', { name: 'Transcoded streams' })).toBeVisible();
  await expect(page.getByRole('button', { name: "New rendition streams" })).toHaveCount(0);

  await page.getByRole('button', { name: 'New transcoded stream', exact: true }).click();
  const dialog = page.getByRole('dialog');
  // No choice to make: the way that is on offer is the stream itself.
  await expect(dialog.getByRole('radio', { name: /separate rendition streams/ })).toHaveCount(0);
  await expect(dialog.getByText('This creates new streams')).toHaveCount(0);
  await dialog.getByRole('checkbox', { name: /^demo\s/ }).check();
  await dialog.getByRole('checkbox', { name: /480p/ }).uncheck();
  await expect(dialog.getByText('Stream demo is transcoded: 3 renditions (1080p, 720p, 360p). Its id and play URLs stay the same.')).toBeVisible();
  await dialog.getByRole('button', { name: 'Add to changes and review' }).click();

  const diff = page.getByRole('dialog').getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('"transcode"');
  await expect(diff).toContainText('"1080p"');
  await expect(diff).toContainText('"360p"');
  await expect(diff).not.toContainText('"480p"');
  // No transcoder entry and no rendition stream: the stream is the only thing that changes.
  await expect(diff).not.toContainText('"transcoders"');
  await expect(diff).not.toContainText('"type": "transcode"');
  await page.getByRole('dialog').getByRole('button', { name: 'Back to editing' }).click();
  await expect(page.getByText(/unsaved change/)).toBeVisible();
});

test('where the separate model is offered it sits next to the default and says what it creates', async ({ page }) => {
  await mockApi(page, { offered: true, setting: false, note: 'This config already has separate rendition streams, so they stay available.' });
  await login(page);
  await page.goto('/#/transcoders');
  await expect(page.getByRole('note').filter({ hasText: 'already has separate rendition streams' })).toBeVisible();
  const create = page.getByRole('button', { name: 'New rendition streams' });
  await expect(create).toHaveAttribute('title', 'This creates new streams (one per rendition), separate from the source stream.');

  await page.getByRole('button', { name: 'New transcoded stream', exact: true }).click();
  const dialog = page.getByRole('dialog');
  const own = dialog.getByRole('radio', { name: /Transcode the stream itself/ });
  await expect(own).toBeChecked();
  await expect(dialog.getByRole('link', { name: 'How the two ways differ' })).toBeVisible();
  await dialog.getByRole('radio', { name: /Create separate rendition streams/ }).check();
  await expect(dialog.getByRole('note')).toContainText('This creates new streams (one per rendition), separate from the source stream.');
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/transcoders-helper.png` });
});

test('a conversion with a confirmable blocker needs a tick, and nothing is written before the diff is confirmed', async ({ page }) => {
  await mockApi(page, { offered: true, setting: true });
  const asked: unknown[] = [];
  const writes: unknown[] = [];
  const dvr = { code: 'rendition_dvr', path: 'streams[1].dvr', message: 'The archive of demo_hd would no longer be served.', confirmable: true };
  await page.route('**/api/v1/transcoders/old/convert/inline', (r) => {
    const body = r.request().postDataJSON() as { confirm?: string[] };
    asked.push(body);
    const confirmed = (body.confirm ?? []).includes('rendition_dvr');
    return r.fulfill(
      json(
        confirmed
          ? proposal({ notes: [{ code: 'dvr_dropped', path: 'streams[1].dvr', message: 'The archive of demo_hd stays on disk but is no longer served.' }] })
          : proposal({ applicable: false, blockers: [dvr] }),
      ),
    );
  });
  await page.route('**/api/v1/config/plan', (r) => r.fulfill(failure));
  await page.route('**/api/v1/config', async (r) => {
    if (r.request().method() === 'PUT') {
      writes.push(r.request().postDataJSON());
      return r.fulfill(json({ revision: 'rev-after' }, 'rev-after'));
    }
    return r.continue();
  });
  await login(page);
  await page.goto('/#/transcoders');
  const row = page.locator('tr[data-id="old"]');
  await row.getByRole('button', { name: 'Convert to stream transcoding' }).click();

  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('Convert to stream transcoding')).toBeVisible();
  await expect(dialog.getByText('every viewer URL and push target keeps working', { exact: false }).first()).toBeVisible();
  // The confirmable blocker blocks until it is ticked.
  await expect(dialog.getByText('The archive of demo_hd would no longer be served.')).toBeVisible();
  const next = dialog.getByRole('button', { name: 'Review the config change' });
  await expect(next).toBeDisabled();
  await expect(dialog.getByRole('region', { name: 'What changes' })).toContainText('Stream demo gets the transcoding of transcoder old.');
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/transcoders-convert.png` });

  await dialog.getByRole('checkbox', { name: /I understand/ }).check();
  await expect(next).toBeEnabled();
  expect(asked).toEqual([{ confirm: [] }, { confirm: ['rendition_dvr'] }]);
  await expect(dialog.getByRole('region', { name: 'Good to know' })).toContainText('no longer served');
  // Unticking asks again and blocks again.
  await dialog.getByRole('checkbox', { name: /I understand/ }).uncheck();
  await expect(next).toBeDisabled();
  await dialog.getByRole('checkbox', { name: /I understand/ }).check();
  await expect(next).toBeEnabled();

  // Nothing is written before the config diff is confirmed.
  expect(writes).toHaveLength(0);
  await next.click();
  const review = page.getByRole('dialog');
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"transcode"');
  await expect(review.getByText('one entry in the audit log')).toBeVisible();
  expect(writes).toHaveLength(0);
  await review.getByRole('button', { name: 'Convert and save' }).click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual(proposal().config);
  // The person lands on the stream, which now transcodes itself.
  await expect(page).toHaveURL(/#\/streams\/demo\/transcoding$/);
});

test('a blocker that cannot be confirmed keeps the review closed', async ({ page }) => {
  await mockApi(page, { offered: true, setting: true });
  const hard = { code: 'ladder_subset', path: 'streams[0].outputs[0]', message: 'The ladder of demo is not all renditions of the transcoder.', confirmable: false };
  await page.route('**/api/v1/transcoders/old/convert/inline', (r) => r.fulfill(json(proposal({ applicable: false, blockers: [hard] }))));
  await login(page);
  await page.goto('/#/transcoders');
  await page.locator('tr[data-id="old"]').getByRole('button', { name: 'Convert to stream transcoding' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('This cannot be converted yet')).toBeVisible();
  await expect(dialog.locator('[data-blocker="ladder_subset"]')).toContainText('not all renditions of the transcoder');
  await expect(dialog.getByRole('checkbox')).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Review the config change' })).toBeDisabled();
  await expect(dialog.getByText('Every viewer URL and push target keeps working.', { exact: true })).toHaveCount(0);
});

test('a stream converts back to separate streams from the Advanced part of its tab', async ({ page }) => {
  await mockApi(page, { offered: true, setting: true }, []);
  await page.route(/\/api\/v1\/streams\/demo$/, async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const real = await route.fetch();
    const body = (await real.json()) as { data: Record<string, unknown> };
    body.data.transcode = { renditions: [{ id: 'hd', video: { codec: 'h264', height: 1080, bitrate_kbps: 5000 } }] };
    return route.fulfill({ response: real, json: body });
  });
  await page.route('**/api/v1/streams/demo/transcode', (r) =>
    r.fulfill(json({ kind: 'inline', stream: 'demo', transcoder: worker('demo~transcode', { kind: 'inline', stream: 'demo' }), renditions: [] })),
  );
  const asked: string[] = [];
  await page.route('**/api/v1/streams/demo/transcode/convert/standalone', (r) => {
    asked.push(r.request().url());
    return r.fulfill(
      json({
        kind: 'standalone',
        stream: 'demo',
        transcoder: 'demo',
        applicable: true,
        config: { streams: [{ id: 'demo' }] },
        changes: [{ path: 'transcoders[0]', message: 'Transcoder demo reads stream demo and makes the stream demo-hd.' }],
        blockers: [],
        notes: [],
      }),
    );
  });
  await login(page);
  await page.goto('/#/streams/demo/transcoding');
  await page.getByRole('button', { name: /Separate streams/ }).click();
  await page.getByRole('button', { name: 'Convert to separate streams' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('region', { name: 'What changes' })).toContainText('makes the stream demo-hd');
  expect(asked).toHaveLength(1);
  await expect(dialog.getByRole('button', { name: 'Review the config change' })).toBeEnabled();
  await dialog.getByRole('button', { name: 'Cancel' }).click();
});
