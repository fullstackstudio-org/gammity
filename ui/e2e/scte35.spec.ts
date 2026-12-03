// SCTE-35 ad breaks from the dashboard: an operator starts an ad break and returns from it on
// the Overview tab of a stream with `processing.scte35.insert`, and both cues show up in the
// SCTE-35 cue list of the Analysis tab. The stream is added through the API first and removed
// at the end, so the other tests keep their two streams. Manual ad breaks are a server-wide
// opt-in (`settings.manual_ad_breaks`): it is switched on for these tests and off again after.

import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const PASSWORD = 'e2e-password-1';
const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

async function admin(playwright: { request: { newContext: (o: { baseURL: string }) => Promise<APIRequestContext> } }) {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const login = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await login.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const rev = async () => ((await (await api.get('/api/v1/config')).json()) as { revision: string }).revision;
  return { api, csrf, rev };
}


/** Sets `settings.manual_ad_breaks` through a full config write. */
async function setManualAdBreaks(api: APIRequestContext, csrf: string, on: boolean) {
  const got = (await (await api.get('/api/v1/config')).json()) as { data: { config: Record<string, unknown> }; revision: string };
  const config = got.data.config as { settings?: Record<string, unknown> };
  config.settings = { ...(config.settings ?? {}), manual_ad_breaks: on };
  const put = await api.put('/api/v1/config', { data: config, headers: { 'X-CSRF-Token': csrf, 'If-Match': got.revision } });
  expect(put.ok(), await put.text()).toBe(true);
}

test.beforeAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  const stream = {
    id: 'ads',
    name: 'Ad channel',
    inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true }],
    outputs: [{ type: 'http_ts', id: 'ts' }],
    processing: { scte35: { pid: 500, insert: true } },
  };
  const reply = await api.post('/api/v1/streams', { data: stream, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(reply.ok(), await reply.text()).toBe(true);
  await setManualAdBreaks(api, csrf, true);
  await api.dispose();
});

test.afterAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  await api.delete('/api/v1/streams/ads', { headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  await setManualAdBreaks(api, csrf, false);
  await api.dispose();
});

test('an operator starts and ends an ad break, and the cues are listed', async ({ page }) => {
  await login(page, 'operator');
  await page.goto('/#/streams/ads');
  const panel = page.getByRole('region', { name: 'Ad break' });
  await expect(panel).toBeVisible();
  await expect(panel.getByText('SCTE-35 on PID 500')).toBeVisible();
  // The PID is in the output PMT once the stream runs.
  await expect(panel.getByText('waiting for the stream')).toHaveCount(0, { timeout: 15_000 });

  await panel.getByLabel('Ad break duration in seconds').fill('45');
  await panel.getByRole('button', { name: 'Ad break now' }).click();
  await panel.getByRole('dialog', { name: 'Start a 45 s ad break?' }).locator('[data-confirm-action]').click();
  await expect(page.getByText(/Ad break started \(event \d+, 45 s\)/)).toBeVisible();

  // The header shows the running break with its countdown.
  const badge = page.locator('[data-ad-break]');
  await expect(badge).toBeVisible({ timeout: 15_000 });
  await expect(badge).toHaveText(/Ad break · \d+:\d{2} left/);

  await panel.getByRole('button', { name: 'Return now' }).click();
  await panel.getByRole('dialog', { name: 'Return to the programme?' }).locator('[data-confirm-action]').click();
  await expect(page.getByText(/Return to the programme sent/)).toBeVisible();
  await expect(badge).toHaveCount(0, { timeout: 15_000 });

  await page.goto('/#/streams/ads/analysis');
  const cues = page.getByRole('region', { name: 'SCTE-35 cues' });
  await expect(cues).toBeVisible();
  const rows = cues.locator('tbody tr');
  await expect(rows).toHaveCount(2, { timeout: 15_000 });
  // Newest first: the return, then the break with its 45 s.
  await expect(rows.nth(0).getByText('In', { exact: true })).toBeVisible();
  await expect(rows.nth(1).getByText('Out', { exact: true })).toBeVisible();
  await expect(rows.nth(1).getByText('45 s')).toBeVisible();
  await expect(rows.nth(1).getByText('splice_insert')).toBeVisible();
  await expect(cues.getByText('splice_insert 2')).toBeVisible();

  // The events of the stream (on Overview) list the cues too.
  await page.goto('/#/streams/ads');
  await expect(page.getByRole('region', { name: 'Events' }).getByText('SCTE-35 cue').first()).toBeVisible();
});

test('an observer sees the cues but not the ad break control', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/streams/ads');
  await expect(page.getByText('Ad channel').first()).toBeVisible();
  await expect(page.getByRole('region', { name: 'Ad break' })).toHaveCount(0);
  await page.goto('/#/streams/ads/analysis');
  await expect(page.getByRole('region', { name: 'SCTE-35 cues' })).toBeVisible();
});

test('without settings.manual_ad_breaks there is no ad break control, and the API refuses', async ({ page, playwright }) => {
  const { api, csrf } = await admin(playwright);
  await setManualAdBreaks(api, csrf, false);
  try {
    const refused = await api.post('/api/v1/streams/ads/scte35', { data: { type: 'out', duration_s: 30 }, headers: { 'X-CSRF-Token': csrf } });
    expect(refused.status()).toBe(403);
    await login(page, 'operator');
    await page.goto('/#/streams/ads');
    await expect(page.getByText('Ad channel').first()).toBeVisible();
    await expect(page.getByRole('region', { name: 'Ad break' })).toHaveCount(0);
  } finally {
    await setManualAdBreaks(api, csrf, true);
    await api.dispose();
  }
});
