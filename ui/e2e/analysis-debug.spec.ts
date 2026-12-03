// The debug tools of the Analysis tab with a mocked server answer: the probe reads as a summary
// (state, facts, the PIDs per program) with the raw response closed behind a disclosure, and a
// capture shows its progress and ends in a download row.
import { expect, test } from '@playwright/test';
import { login } from './helpers';

const pid = (n: number, kind: string, label: string, extra: Record<string, unknown> = {}) => ({
  pid: n,
  kind,
  label,
  bitrate_bps: 1_000_000,
  cc_errors: 0,
  packets: 100,
  pes_start_errors: 0,
  pes_length_errors: 0,
  scrambled: false,
  ...extra,
});
const probeAnswer = {
  ok: true,
  summary: 'Receiving 4.20 Mbit/s with 1 program and 4 PIDs',
  details: [{ label: 'Window', value: '5 s' }],
  latency_ms: 5200,
  kind: 'udp',
  bytes: 2_600_000,
  first_data_ms: 340,
  analyzer: {
    bitrate_bps: 4_200_000,
    packets: 10,
    cc_errors: 2,
    onair: true,
    pcr_discontinuities: 0,
    pcr_jitter_us: 0,
    pcr_repetition_errors: 0,
    pes_length_errors: 0,
    pes_start_errors: 0,
    scrambled: false,
    sync_errors: 0,
    tei_errors: 0,
    pids: [
      pid(0, 'psi', 'PAT'),
      pid(256, 'video', 'H.264 video', { program: 1, codec: 'H.264' }),
      pid(257, 'audio', 'AAC audio', { program: 1, codec: 'AAC', language: 'eng', cc_errors: 2 }),
    ],
  },
};

test('the probe result is a summary first, the raw response stays closed', async ({ page }) => {
  await page.route('**/api/v1/inputs/probe', (r) => r.fulfill({ json: { ok: true, revision: '', data: probeAnswer } }));
  await login(page, 'admin');
  await page.goto('/#/streams/demo/analysis?view=debug');
  const nav = page.getByRole('navigation', { name: 'Analysis views' });
  await expect(nav.getByRole('link')).toHaveText(['Streams', 'Log', 'Debug tools']);

  await page.getByRole('button', { name: 'Probe', exact: true }).click();
  const result = page.getByRole('status').filter({ hasText: 'Input answers' });
  await expect(result).toContainText('Receiving 4.20 Mbit/s');
  await expect(result).toContainText('340 ms');
  await expect(result.getByText('Program 1')).toBeVisible();
  const rows = result.locator('tbody tr');
  await expect(rows).toHaveCount(3);
  await expect(rows.filter({ hasText: 'AAC audio' })).toContainText('eng');
  // Raw JSON is behind a closed disclosure.
  await expect(result.locator('pre')).toBeHidden();
  await result.getByText('Show raw response').click();
  await expect(result.locator('pre')).toContainText('"first_data_ms": 340');
  await expect(result.getByRole('button', { name: 'Copy the raw response' })).toBeVisible();
});

test('a failed probe says why', async ({ page }) => {
  const failed = { ok: false, summary: 'no data arrived within 5 s', details: [], latency_ms: 5000, kind: 'udp', bytes: 0 };
  await page.route('**/api/v1/inputs/probe', (r) => r.fulfill({ json: { ok: true, revision: '', data: failed } }));
  await login(page, 'admin');
  await page.goto('/#/streams/demo/analysis?view=debug');
  await page.getByRole('button', { name: 'Probe', exact: true }).click();
  const result = page.getByRole('status').filter({ hasText: 'Input does not answer' });
  await expect(result).toContainText('no data arrived within 5 s');
  await expect(result.getByText('no data', { exact: true })).toBeVisible();
});

test('a capture shows its progress and ends in a download row', async ({ page }) => {
  await page.route(/\/api\/v1\/streams\/demo\/capture/, async (r) => {
    if (r.request().url().includes('seconds=0')) return r.fulfill({ status: 400, json: { ok: false, error: { code: 'invalid', message: 'seconds' } } });
    await new Promise((done) => setTimeout(done, 1200));
    return r.fulfill({ status: 200, contentType: 'video/mp2t', body: Buffer.alloc(188 * 20) });
  });
  await login(page, 'admin');
  await page.goto('/#/streams/demo/analysis?view=debug');
  await page.getByLabel('Seconds').selectOption('5');
  await page.getByRole('button', { name: 'Capture', exact: true }).click();
  await expect(page.getByRole('progressbar', { name: 'Capture progress' })).toBeVisible();
  const done = page.getByRole('link', { name: 'Download' });
  await expect(done).toHaveAttribute('download', 'demo-output-5s.ts');
  await expect(page.getByText('Outgoing stream, 5 seconds,')).toBeVisible();
});
