// The form design of the Processing and Inputs tabs of a stream (the UX pilot): sections with a
// plain-language title and explanation, per-section "More options", a "Switch to" button with a
// confirmation on every input that is not on air, and the failover section that says what
// "Follow global" and "Custom" mean. A stream "MTV" with a DVB input and two backups is added
// through the API first and removed at the end.
//
// GAMMITY_UX_SHOTS=<name> also writes screenshots (1440 and 390 wide) of the screens to
// ui/test-results/ux/<name>/, for a before/after comparison of a design change.

import { expect, test, type APIRequestContext, type Page } from './test';
import { PORT } from './worker';
import { mkdirSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CONFIG } from './helpers';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const PASSWORD = 'e2e-password-1';
const port = PORT;
const SHOTS = process.env.GAMMITY_UX_SHOTS;
const shotDir = SHOTS ? join(here, '..', 'test-results', 'ux', SHOTS) : '';
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const configInFile = (): any => JSON.parse(readFileSync(CONFIG, 'utf8'));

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

/** Sets `ui.review_changes` through a full config write (serve.mjs turns it on for the other specs). */
async function setReview(api: APIRequestContext, csrf: string, on: boolean) {
  const got = (await (await api.get('/api/v1/config')).json()) as { data: { config: Record<string, unknown> }; revision: string };
  const config = got.data.config as { ui?: Record<string, unknown> };
  config.ui = { ...(config.ui ?? {}), review_changes: on };
  const put = await api.put('/api/v1/config', { data: config, headers: { 'X-CSRF-Token': csrf, 'If-Match': got.revision } });
  expect(put.ok(), await put.text()).toBe(true);
}

let ownAdapter = false;
let adapterId = 'uxt';

test.beforeAll(async ({ playwright, gammity }, testInfo) => {
  await gammity.forFile(testInfo.file);
  const { api, csrf, rev } = await admin(playwright);
  // The DVB spec may have added an adapter on device 0 already: use it, or add one.
  const cfg = ((await (await api.get('/api/v1/config')).json()) as { data: { config: { adapters?: { id: string; adapter: number }[] } } }).data.config;
  const existing = cfg.adapters?.find((a) => Number(a.adapter ?? 0) === 0);
  if (existing) adapterId = existing.id;
  else {
    const adapter = { id: adapterId, name: 'Terrestrial', adapter: 0, tune: { system: 'dvbt2', frequency_mhz: 498, bandwidth_mhz: 8, plp_id: 0 } };
    const made = await api.post('/api/v1/adapters', { data: adapter, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
    expect(made.ok(), await made.text()).toBe(true);
    ownAdapter = true;
  }
  const stream = {
    id: 'mtv',
    name: 'MTV',
    inputs: [
      { type: 'dvb', id: 'dvb', adapter: adapterId, pnr: 101 },
      { type: 'file', id: 'backup', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true },
      { type: 'udp', id: 'spare', address: '127.0.0.1', port: 15999 },
      // A still picture as the fallback: its file does not exist, so it shows as failing.
      { type: 'image', id: 'slate', path: '/nonexistent/slate.png' },
    ],
    outputs: [{ type: 'http_ts', id: 'ts' }],
    processing: { set_pnr: 101, service: { name: 'MTV', provider: 'Demo' } },
  };
  const reply = await api.post('/api/v1/streams', { data: stream, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(reply.ok(), await reply.text()).toBe(true);
  // A stream with one input: the failover section says it needs a second one.
  const solo = { id: 'solo', name: 'Solo', inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true }], outputs: [{ type: 'http_ts', id: 'ts' }] };
  const made = await api.post('/api/v1/streams', { data: solo, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(made.ok(), await made.text()).toBe(true);
  // The default of a new install: Save applies at once, with Undo.
  await setReview(api, csrf, false);
  await api.dispose();
});

test.afterAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  await api.delete('/api/v1/streams/mtv', { headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  await api.delete('/api/v1/streams/solo', { headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  if (ownAdapter) await api.delete(`/api/v1/adapters/${adapterId}`, { headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  await setReview(api, csrf, true);
  await api.dispose();
});

/** Opens every closed disclosure (Advanced, More options) on the page or in a drawer. */
async function openAll(page: Page, within = page.locator('body')) {
  for (const head of await within.locator('button[aria-expanded="false"]').filter({ hasText: /(Advanced|More options|Scrambling)/ }).all()) {
    if (await head.isVisible()) await head.click();
  }
}

async function shoot(page: Page, name: string, opts: { fullPage?: boolean; locator?: ReturnType<Page['locator']> } = {}) {
  if (!SHOTS) return;
  mkdirSync(shotDir, { recursive: true });
  // Let the live numbers and animations settle.
  await page.waitForTimeout(400);
  if (opts.locator) await opts.locator.screenshot({ path: join(shotDir, `${name}.png`) });
  else await page.screenshot({ path: join(shotDir, `${name}.png`), fullPage: opts.fullPage ?? true });
}

test('screenshots of the pilot screens', async ({ browser }) => {
  test.skip(!SHOTS, 'GAMMITY_UX_SHOTS is not set');
  test.setTimeout(180_000);
  for (const [w, h] of [
    [1440, 900],
    [390, 844],
  ] as const) {
    const context = await browser.newContext({ viewport: { width: w, height: h } });
    const page = await context.newPage();
    await login(page, 'admin');
    await page.goto('/#/streams/mtv/processing');
    await expect(page.getByRole('navigation', { name: 'Stream sections' })).toBeVisible();
    await shoot(page, `processing-${w}`);
    await openAll(page);
    await shoot(page, `processing-open-${w}`);

    await page.goto('/#/streams/mtv/inputs');
    await expect(page.getByRole('button', { name: 'Edit input dvb' })).toBeVisible();
    // Wait until the file backup runs, so the rows show live state.
    await page.waitForTimeout(3000);
    await shoot(page, `inputs-${w}`);
    const failover = page.getByRole('region', { name: 'Failover' }).first();
    await failover.scrollIntoViewIfNeeded();
    await shoot(page, `failover-${w}`, { locator: failover });
    // Every failover option, also the ones under More options (nothing is saved).
    await openAll(page, failover);
    await shoot(page, `failover-all-${w}`, { locator: failover });

    await page.getByRole('button', { name: 'Edit input dvb' }).click();
    const drawer = page.getByRole('dialog');
    await expect(drawer).toBeVisible();
    await page.waitForTimeout(600);
    await shoot(page, `drawer-${w}`, { fullPage: false });
    await page.keyboard.press('Escape');

    // The Add input wizard: the illustrated choices and the check step (cancelled).
    await page.getByRole('button', { name: 'Add input', exact: true }).first().click();
    const wiz = page.getByRole('dialog', { name: 'Add input' });
    await expect(wiz.getByRole('radio', { name: /^DVB/ })).toBeVisible();
    await page.waitForTimeout(500);
    await shoot(page, `wizard-kind-${w}`, { fullPage: false });
    await wiz.getByRole('radio', { name: /^File/ }).click();
    await wiz.getByLabel('File path').fill('/var/lib/gammity/media/loop.ts');
    await shoot(page, `wizard-where-${w}`, { fullPage: false });
    await wiz.getByRole('button', { name: 'Next' }).click();
    await shoot(page, `wizard-check-${w}`, { fullPage: false });
    await wiz.getByRole('button', { name: 'Cancel' }).click();

    // A stream with one input.
    await page.goto('/#/streams/solo/inputs');
    await expect(page.getByRole('button', { name: 'Edit input main' })).toBeVisible();
    await page.waitForTimeout(1500);
    await shoot(page, `inputs-one-${w}`);
    await page.goto('/#/streams/mtv/inputs');
    await expect(page.getByRole('button', { name: 'Edit input dvb' })).toBeVisible();

    // The confirmation of a switch by hand (cancelled).
    const switchTo = page.getByRole('button', { name: 'Switch to input backup' });
    if (await switchTo.isVisible()) {
      await switchTo.click();
      await expect(page.getByRole('dialog')).toBeVisible();
      await shoot(page, `switch-confirm-${w}`, { fullPage: false });
      await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();
    }
    await context.close();
  }
});

test('Processing: sections with plain labels, and More options per section', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/mtv/processing');
  for (const name of ['Service', 'Audio and subtitles', 'PIDs', 'Program tables', 'Ad markers (SCTE-35)', 'Timestamps', 'Encryption']) {
    await expect(page.getByRole('region', { name, exact: true }), name).toBeVisible();
  }
  const service = page.getByRole('region', { name: 'Service', exact: true });
  await expect(service.getByLabel('Program number')).toHaveValue('101');
  await expect(service.getByLabel('Channel name')).toHaveValue('MTV');
  // A help line says what the field does and what empty means.
  // The first sentence shows; the rest (what empty means) is behind its More.
  await expect(service.getByText(/The program number \(service id\) the outgoing stream gets/)).toBeVisible();
  await service.getByRole('button', { name: 'More', exact: true }).first().click();
  await expect(service.getByText(/Empty: the program number of the input is kept/)).toBeVisible();
  // No raw keys as labels.
  for (const raw of ['Set pnr', 'Scte35', 'Pid map', 'Set tsid', 'Set onid']) await expect(page.getByText(raw, { exact: true })).toHaveCount(0);
  // The settings few people change wait under the section's own More options.
  const more = service.getByRole('button', { name: /More options/ });
  await expect(more).toHaveAttribute('aria-expanded', 'false');
  await more.click();
  await expect(service.getByLabel('Transport stream ID')).toBeVisible();
  // Options read as words; the stored value stays the same.
  const tables = page.getByRole('region', { name: 'Program tables', exact: true }).getByRole('radiogroup', { name: 'Program tables' });
  await expect(tables.getByRole('radio', { name: /Rebuild for this stream/ })).toBeChecked();
  // Ad markers: the toggle says what it does; on, the PID appears.
  const ads = page.getByRole('region', { name: 'Ad markers (SCTE-35)' });
  await expect(ads.getByLabel('Ad marker PID')).toHaveCount(0);
  await ads.getByLabel('Let operators insert ad breaks').check();
  await expect(ads.getByLabel('Ad marker PID')).toBeVisible();
  const bar = page.getByRole('region', { name: 'Unsaved changes' });
  await bar.getByRole('button', { name: 'Discard' }).click();
  await bar.locator('[data-confirm-action]').click();
});

test('Inputs: Switch to asks first, then the list shows the new input on air', async ({ page, browser }) => {
  // An observer sees the state but no switch.
  const observer = await (await browser.newContext()).newPage();
  await login(observer, 'observer');
  await observer.goto('/#/streams/mtv/inputs');
  await expect(observer.getByRole('button', { name: 'Edit input dvb' })).toBeVisible();
  await expect(observer.getByRole('button', { name: /^Switch to input/ })).toHaveCount(0);
  await observer.context().close();

  await login(page, 'operator');
  await page.goto('/#/streams/mtv/inputs');
  const dvbRow = page.getByRole('listitem').filter({ has: page.getByRole('button', { name: 'Edit input dvb' }) });
  await expect(dvbRow.getByText(/On air/).first()).toBeVisible({ timeout: 15_000 });
  // Every row that is not on air has the button; the one on air has none.
  await expect(dvbRow.getByRole('button', { name: /^Switch to/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Switch to input spare' })).toBeVisible();

  await page.getByRole('button', { name: 'Switch to input backup' }).click();
  const dialog = page.getByRole('dialog', { name: 'Switch MTV to input 2?' });
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('Viewers get a short splice.');
  // Cancel changes nothing.
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  await expect(dvbRow.getByText(/On air/).first()).toBeVisible();

  await page.getByRole('button', { name: 'Switch to input backup' }).click();
  await page.getByRole('dialog', { name: 'Switch MTV to input 2?' }).getByRole('button', { name: 'Switch to input 2' }).click();
  const backupRow = page.getByRole('listitem').filter({ has: page.getByRole('button', { name: 'Edit input backup' }) });
  await expect(backupRow.getByText(/On air/).first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole('button', { name: 'Switch to input dvb' })).toBeVisible();

  // Back to automatic selection.
  await page.getByRole('switch', { name: 'Automatic input selection' }).click();
  await expect(dvbRow.getByText(/On air/).first()).toBeVisible({ timeout: 20_000 });
});

test('Inputs: the failover section says how failover works, shows the defaults per row and offers a reset', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/mtv/inputs');
  const failover = page.getByRole('region', { name: 'Failover', exact: true });
  await expect(failover.getByText(/A stream plays its first healthy input/)).toBeVisible();
  // The order as a chain, the fallback last.
  await expect(failover.getByRole('list', { name: 'Failover order' }).getByRole('listitem')).toHaveCount(4);
  await expect(failover.getByRole('list', { name: 'Failover order' })).toContainText('Fallback');
  await expect(failover.getByRole('link', { name: 'Settings › Stream defaults' })).toBeVisible();

  // The conditions are switches with plain words; the defaults show as state and marker.
  const fail = failover.getByRole('region', { name: 'When does an input fail?' });
  await expect(fail.getByRole('switch', { name: 'No data' })).toBeChecked();
  await expect(fail.getByRole('switch', { name: /^No program tables/ })).toBeChecked();
  await expect(fail.getByRole('switch', { name: 'Scrambled' })).not.toBeChecked();
  await expect(fail.getByRole('switch', { name: 'Continuity errors' })).not.toBeChecked();
  await expect(fail.getByRole('switch', { name: 'Low bit rate' })).not.toBeChecked();
  await expect(fail.locator('[data-default]').first()).toHaveText(/^Server default(: on)?$/);
  // The number of a row is a normal field under its help, the default as the placeholder.
  await expect(fail.getByLabel('No data: seconds before the input counts as failed')).toHaveAttribute('placeholder', '2');
  await expect(failover.getByLabel('Switch to a backup: seconds the input must have failed')).toHaveAttribute('placeholder', /^\d+$/);

  // Changing a row writes an override and offers the reset on that row only.
  await fail.getByRole('switch', { name: 'Low bit rate' }).click();
  const low = fail.locator('[data-setting="backup.cond.low_bitrate"]');
  await expect(low.getByRole('button', { name: 'Use the server default' })).toBeVisible();
  await expect(low.getByLabel('Low bit rate: percentage of the normal bit rate')).toHaveAttribute('placeholder', '50');
  await low.getByRole('button', { name: 'Use the server default' }).click();
  await expect(fail.getByRole('switch', { name: 'Low bit rate' })).not.toBeChecked();
  await expect(low.getByRole('button', { name: 'Use the server default' })).toHaveCount(0);

  // The way the input on air is chosen, in words.
  await expect(failover.getByRole('radio', { name: /Automatic, with return/ })).toBeChecked();
  await expect(failover.getByRole('radio', { name: /Manual only/ })).toBeVisible();

  // More options: the warm backup while the input degrades.
  await failover.getByRole('button', { name: /More options/ }).click();
  await expect(failover.getByRole('switch', { name: 'Start a backup when the input on air degrades' })).not.toBeChecked();
  await failover.getByRole('switch', { name: 'Start a backup when the input on air degrades' }).click();
  await expect(failover.getByLabel('Seconds a backup keeps running after the input on air recovered')).toBeVisible();
  const bar = page.getByRole('region', { name: 'Unsaved changes' });
  if (await bar.getByRole('button', { name: 'Discard' }).isVisible()) {
    await bar.getByRole('button', { name: 'Discard' }).click();
    await bar.locator('[data-confirm-action]').click();
  }

  // One input: failover needs a second one.
  await page.goto('/#/streams/solo/inputs');
  const solo = page.getByRole('region', { name: 'Failover', exact: true });
  await expect(solo.getByText(/Failover needs a second input/)).toBeVisible();
  await solo.getByRole('button', { name: 'Add backup input' }).click();
  await expect(page.getByRole('dialog', { name: 'Add input' })).toBeVisible();
  await page.getByRole('dialog', { name: 'Add input' }).getByRole('button', { name: 'Cancel' }).click();
});

test('Inputs: Add input is a guided flow, Save applies at once with Undo, and every row has Remove', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/mtv/inputs');
  await expect(page.getByRole('button', { name: /^Edit input/ })).toHaveCount(4);

  await page.getByRole('button', { name: 'Add input', exact: true }).first().click();
  const wiz = page.getByRole('dialog', { name: 'Add input' });
  // Step 1: the kinds as large choices; picking one goes on by itself.
  for (const name of [/^DVB/, /^SRT/, /^UDP \/ multicast/, /^HTTP \/ HLS/, /^File/, /^Media/]) await expect(wiz.getByRole('radio', { name })).toBeVisible();
  await expect(wiz.getByRole('button', { name: 'Next' })).toBeDisabled();
  await wiz.getByRole('radio', { name: /^File/ }).click();
  // Step 2: only the fields of that kind, no tabs.
  await expect(wiz.getByRole('tab')).toHaveCount(0);
  await expect(wiz.getByRole('button', { name: 'Next' })).toBeDisabled();
  await wiz.getByLabel('File path').fill('/srv/slate.ts');
  await wiz.getByRole('button', { name: 'Next' }).click();
  // Step 3: check and the place in the list (no name: inputs are numbered).
  await expect(wiz.getByLabel('Name')).toHaveCount(0);
  await expect(wiz).toContainText('Input 5, a backup');
  await wiz.getByRole('button', { name: 'Add input' }).click();
  await expect(page.getByRole('button', { name: /^Edit input/ })).toHaveCount(5);

  // Save writes at once (review is off) and offers Undo and Details.
  const bar = page.getByRole('region', { name: 'Unsaved changes' });
  await bar.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'Review the changes' })).toHaveCount(0);
  const toast = page.getByRole('status').filter({ hasText: /^\s*Saved\b/ });
  await expect(toast).toBeVisible();
  await expect(toast.getByRole('button', { name: 'Undo' })).toBeVisible();
  await toast.getByRole('button', { name: 'Details' }).click();
  await expect(page.getByRole('dialog', { name: 'The saved change' })).toContainText('/srv/slate.ts');
  await page.getByRole('dialog', { name: 'The saved change' }).getByRole('button', { name: 'Done' }).click();
  await expect.poll(() => configInFile().streams.find((x: { id: string }) => x.id === 'mtv').inputs.length).toBe(5);

  // Remove from the row menu, with a confirmation in place; then Save, and Undo puts it back.
  await page.getByRole('button', { name: 'More actions for input 1' }).click();
  await page.getByRole('menuitem', { name: 'Remove input 1' }).click();
  await page.getByRole('dialog', { name: 'Remove input 5?' }).locator('[data-confirm-action]').click();
  await expect(page.getByRole('button', { name: /^Edit input/ })).toHaveCount(4);
  await bar.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => configInFile().streams.find((x: { id: string }) => x.id === 'mtv').inputs.length).toBe(4);
  await page.getByRole('status').filter({ hasText: /^\s*Saved\b/ }).last().getByRole('button', { name: 'Undo' }).click();
  await expect(page.getByText('Change undone.')).toBeVisible();
  await expect.poll(() => configInFile().streams.find((x: { id: string }) => x.id === 'mtv').inputs.length).toBe(5);
  await expect(page.getByRole('button', { name: /^Edit input/ })).toHaveCount(5);
});
