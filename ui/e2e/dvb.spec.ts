// DVB pages against a real `gammity run` with the fake DVB backend (`GAMMITY_DVB_BACKEND=fake:...`,
// see e2e/serve.mjs and e2e/dvb/make-ts.mjs): adapter list and detail, the scan wizard and the
// editors. No DVB card is needed. The tests run in file order and share one config file.
import { pick } from './pick';
import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const CONFIG = join(here, '.run', 'config.json');
const PASSWORD = 'e2e-password-1';

interface Stream {
  id: string;
  name?: string;
  inputs: { type: string; id: string; adapter?: string; pnr?: number }[];
  outputs?: { type: string; id: string }[];
}
interface Adapter {
  id: string;
  adapter?: number;
  tune: { system: string; frequency_mhz: number };
}

const fileConfig = () => JSON.parse(readFileSync(CONFIG, 'utf8')) as { streams?: Stream[]; adapters?: Adapter[] };

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

const revision = async (page: Page) => ((await (await page.request.get('/api/v1/config')).json()) as { revision: string }).revision;

// The two adapters of the scenario are added through the API first: the config of the other
// tests stays free of them, and this is how an operator would add them.
test.beforeAll(async ({ playwright }) => {
  const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const login = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await login.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const adapters = [
    { id: 't1', name: 'Terrestrial demo', adapter: 0, tune: { system: 'dvbt2', frequency_mhz: 498, bandwidth_mhz: 8, plp_id: 0 } },
    {
      id: 's1',
      name: 'Satellite demo',
      adapter: 1,
      tune: { system: 'dvbs2', frequency_mhz: 11778, polarization: 'v', symbol_rate: 27500 },
      lnb: { type: 'universal' },
    },
  ];
  for (const adapter of adapters) {
    const rev = ((await (await api.get('/api/v1/config')).json()) as { revision: string }).revision;
    const reply = await api.post('/api/v1/adapters', { data: adapter, headers: { 'X-CSRF-Token': csrf, 'If-Match': rev } });
    expect(reply.ok(), await reply.text()).toBe(true);
  }
  await api.dispose();
});

test('the adapter list shows lock and SNR, and a lost lock appears within seconds', async ({ page }) => {
  await login(page, 'admin');
  await page.getByRole('navigation', { name: 'Main menu' }).getByRole('link', { name: 'DVB', exact: true }).click();
  const t1 = page.locator('tr[data-adapter="t1"]');
  await expect(t1).toBeVisible();
  await expect(t1.getByText('Locked')).toBeVisible();
  await expect(t1.getByText('14.2 dB')).toBeVisible();
  await expect(t1.getByText('DVB-T2')).toBeVisible();
  // The satellite adapter locks, then the scenario loses lock for good after six seconds.
  const s1 = page.locator('tr[data-adapter="s1"]');
  await expect(s1.getByText('No lock')).toBeVisible({ timeout: 20_000 });
});

test('adapter detail: signal, services, events and the devices view', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/t1');
  await expect(page.getByRole('heading', { name: 'Terrestrial demo' })).toBeVisible();
  await expect(page.getByRole('img', { name: 'SNR of the last five minutes' })).toBeVisible();
  const sections = page.getByRole('navigation', { name: 'Adapter sections' });
  await sections.getByRole('link', { name: /^Services/ }).click();
  const services = page.locator('table[data-table="services"]');
  await expect(services.getByText('Demo One')).toBeVisible();
  await expect(services.getByText('Demo Radio')).toBeVisible();
  await expect(services.getByText('Scrambled')).toBeVisible();
  await sections.getByRole('link', { name: /^Events/ }).click();
  await expect(page.locator('table[data-table="events"]').getByText('Locked')).toBeVisible();

  await page.goto('/#/adapters/+devices');
  const dev = page.locator('tr[data-device="2/0"]');
  await expect(dev.getByText('Not accessible')).toBeVisible();
  await expect(dev.getByText(/video group/).first()).toBeVisible();
  await expect(page.locator('tr[data-device="0/0"]').getByRole('link', { name: 't1' })).toBeVisible();
});

test('an adapter and a DVB stream are made through the editors', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/+new');
  await page.getByLabel(/^ID/).fill('c1');
  await page.getByLabel('Name', { exact: true }).fill('Cable demo');
  // Adapter 0 is the terrestrial tuner of t1; the cable tuner of the scenario is adapter 2.
  await page.getByLabel('Adapter', { exact: true }).fill('2');
  await page.getByRole('navigation', { name: 'Adapter sections' }).getByRole('link', { name: /^Tuning/ }).click();
  await pick(page, page.getByLabel('Delivery system'), /DVB-C \(cable\)/);
  await page.getByLabel('Frequency (MHz)').fill('346');
  await page.getByLabel('Symbol rate').fill('6875');
  await page.getByRole('button', { name: 'Create adapter' }).click();
  await expect(page.getByRole('heading', { name: 'Cable demo' })).toBeVisible();
  expect(fileConfig().adapters?.some((a) => a.id === 'c1' && a.tune.system === 'dvbc')).toBe(true);

  // A DVB stream from a service of the terrestrial adapter: the wizard starts at its Outputs step
  // with the service as the source.
  await page.goto('/#/adapters/t1/services');
  await page.locator('table[data-table="services"] tr', { hasText: 'Demo Radio' }).getByRole('button', { name: 'Create stream' }).click();
  const wizard = page.getByRole('dialog', { name: 'New stream' });
  const step = wizard.locator('.step:not([hidden])');
  await expect(step.getByRole('checkbox', { name: /^HTTP-TS/ })).toBeChecked();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await expect(step.getByLabel(/^ID/)).toHaveValue('demo-radio');
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByRole('button', { name: 'Review and create' }).click();
  const review = page.getByRole('dialog', { name: 'Create stream' });
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"adapter": "t1"');
  await review.getByRole('button', { name: /^Create stream/ }).click();
  await expect(page.getByRole('heading', { name: 'Demo Radio' })).toBeVisible();
  const made = fileConfig().streams?.find((s) => s.id === 'demo-radio');
  expect(made?.inputs[0]).toMatchObject({ type: 'dvb', adapter: 't1', pnr: 103 });

  // The drawer of the input shows the state of its adapter.
  await page.getByRole('link', { name: 'Inputs', exact: true }).click();
  await page.getByRole('button', { name: /^Edit input dvb/ }).click();
  await expect(page.getByRole('dialog').getByRole('link', { name: /Locked/ })).toBeVisible();
});

test('edit an adapter in place: tuning next to the live signal, filters next to the demux, one save', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/s1/tuning');
  // The signal of the tuner is on screen next to the tuning settings.
  const signal = page.getByRole('region', { name: 'Signal now' });
  await expect(signal).toContainText('SNR');
  await page.getByLabel('Symbol rate').fill('27501');
  await page.getByRole('navigation', { name: 'Adapter sections' }).getByRole('link', { name: /^Filters/ }).click();
  await expect(page.getByRole('region', { name: 'Demux filters' })).toBeVisible();
  await page.getByLabel(/^Lock timeout/).fill('45');
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toContainText('2 unsaved changes');

  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('27501');
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('Adapter s1 saved.')).toBeVisible();
  const s1 = fileConfig().adapters?.find((a) => a.id === 's1') as unknown as { tune: { symbol_rate: number }; lock_timeout_s: number };
  expect(s1.tune.symbol_rate).toBe(27501);
  expect(s1.lock_timeout_s).toBe(45);
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).not.toContainText('unsaved change');
  await expect(page.getByRole('region', { name: 'Demux filters' })).toBeVisible();
});

test('the scan wizard creates two streams in one config change and reports a taken id first', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/t1/scan');
  await page.getByRole('button', { name: 'Start scan' }).click();
  await expect(page.getByText('Scan finished')).toBeVisible({ timeout: 30_000 });
  await page.getByRole('button', { name: 'Choose services' }).click();

  await page.getByRole('checkbox', { name: 'Select Demo One' }).check();
  await page.getByRole('checkbox', { name: 'Select Demo Two HD' }).check();
  await expect(page.getByText('2 of 3 selected')).toBeVisible();
  await page.getByRole('button', { name: 'Choose outputs' }).click();
  await page.getByRole('button', { name: 'Review the streams' }).click();

  const preview = page.locator('table[data-table="scan-preview"]');
  await expect(preview.getByText('demo-one', { exact: true })).toBeVisible();
  await expect(preview.getByText('demo-two-hd', { exact: true })).toBeVisible();

  const before = await revision(page);
  const streamsBefore = fileConfig().streams?.length ?? 0;
  await page.getByRole('button', { name: 'Create 2 streams' }).click();
  await expect(page.locator('#done-h')).toHaveText('2 streams created');

  const after = await revision(page);
  expect(after).not.toBe(before);
  const streams = fileConfig().streams ?? [];
  expect(streams.length).toBe(streamsBefore + 2);
  for (const id of ['demo-one', 'demo-two-hd']) {
    expect(streams.find((s) => s.id === id)?.inputs[0]).toMatchObject({ type: 'dvb', adapter: 't1' });
  }
  await expect(page.locator('[data-created]').getByRole('link', { name: 'Demo One' })).toBeVisible();

  // Both streams run: they read their program from the adapter (the replayed fixture can show
  // continuity errors under load, which makes a running stream "Degraded").
  await page.goto('/#/streams');
  for (const name of ['Demo One', 'Demo Two HD']) {
    await expect(page.getByRole('row').filter({ hasText: name }).getByText(/^(On air|Degraded)/).first()).toBeVisible({ timeout: 30_000 });
  }

  // Scanning again and choosing a service that already has a stream: the id clash is reported
  // on the review step, before anything is sent.
  await page.goto('/#/adapters/t1/scan');
  await page.getByRole('button', { name: 'Start scan' }).click();
  await expect(page.getByText('Scan finished')).toBeVisible({ timeout: 30_000 });
  await page.getByRole('button', { name: 'Choose services' }).click();
  await expect(page.getByText('Already read by stream demo-one')).toBeVisible();
  await page.getByRole('checkbox', { name: 'Select Demo One' }).check();
  await page.getByRole('button', { name: 'Choose outputs' }).click();
  await page.getByRole('button', { name: 'Review the streams' }).click();
  await expect(page.locator('[data-notes]').getByText(/stream id demo-one is already taken, so this stream becomes demo-one-2/)).toBeVisible();
  const taken = fileConfig().streams?.length ?? 0;
  expect(taken).toBe(streamsBefore + 2);
});

test('an observer sees the adapters but no controls to change them', async ({ browser }) => {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, 'observer');
  await page.goto('/#/adapters/t1');
  await expect(page.getByRole('heading', { name: 'Terrestrial demo' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Restart adapter' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Scan for services' })).toHaveCount(0);
  await context.close();
});
