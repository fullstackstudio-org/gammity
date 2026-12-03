// DVB pages against a real `gammity run` with the fake DVB backend (`GAMMITY_DVB_BACKEND=fake:...`,
// see e2e/serve.mjs and e2e/dvb/make-ts.mjs): adapter list and detail, the scan wizard and the
// editors. No DVB card is needed. The tests run in file order and share one config file.
import { ADAPTER_PLACEMENT } from '../src/lib/adapterplacement';
import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { openAdvanced } from './helpers';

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
  tune: { system: string; frequency_mhz: number; symbol_rate?: number; modulation?: string };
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

test('the adapter rows show lock, C/N and the tuning, and a lost lock appears within seconds', async ({ page }) => {
  await login(page, 'admin');
  await page.getByRole('navigation', { name: 'Main menu' }).getByRole('link', { name: 'DVB', exact: true }).click();
  const t1 = page.locator('[data-adapter="t1"]');
  await expect(t1).toBeVisible();
  await expect(t1.getByText('Locked', { exact: true })).toBeVisible();
  await expect(t1.getByText('14.2 dB')).toBeVisible();
  await expect(t1.getByText('DVB-T2', { exact: true })).toBeVisible();
  await expect(t1.getByText('498 MHz', { exact: true })).toBeVisible();
  // The C/N figure is named C/N here and nowhere SNR; a row of an adapter with a name shows it, not the frequency.
  await expect(t1.getByText('C/N', { exact: true })).toBeVisible();
  await expect(t1.getByRole('link', { name: 'Terrestrial demo', exact: true })).toBeVisible();
  // The satellite adapter locks, then the scenario loses lock for good after six seconds. It
  // says so once, with the cause and what to do (no sentence repeated under every row).
  const s1 = page.locator('[data-adapter="s1"]');
  await expect(s1.getByText('No lock', { exact: true })).toBeVisible({ timeout: 20_000 });
  await expect(s1.locator('.cause')).toHaveCount(1);
  await expect(s1.locator('.cause')).toContainText('No lock since');
  await expect(s1.getByText('11778 MHz V', { exact: true })).toBeVisible();
  await expect(s1.getByText('27500 kS/s')).toBeVisible();
  // A lost lock is no uncorrected-block alarm and a bare counter never shows.
  await expect(s1.getByText('uncorrected')).toHaveCount(0);
});

test('adapter detail: signal, services, events and the devices view', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/t1');
  await expect(page.getByRole('heading', { name: 'Terrestrial demo' })).toBeVisible();
  // The charts show once the card has had lock.
  await expect(page.getByRole('img', { name: 'SNR of the last five minutes' })).toBeVisible({ timeout: 20_000 });
  // The header: the id and device node, the tuning as one line, the actions at the right (Delete is in the menu).
  await expect(page.getByLabel('Current tuning')).toContainText('498 MHz');
  await expect(page.getByRole('link', { name: 'Scan for services' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Restart adapter' })).toBeVisible();
  // The key figures, and the lock bits as one calm line while all are set.
  const figures = page.getByRole('region', { name: 'Adapter key figures' });
  for (const label of ['Lock', 'C/N', 'Signal', 'Errors', 'Bit rate', 'Readers']) await expect(figures).toContainText(label);
  await expect(page.getByText('All lock indicators OK')).toBeVisible();
  // BER is zero or tiny here: the second chart then counts uncorrected blocks, not an exponent axis.
  await expect(page.getByRole('group', { name: 'Errors, last five minutes' })).toBeVisible();
  // The tuner is one row with a Change action, not a select; the device identity sits under More options.
  await expect(page.getByTestId('tune-hint')).toContainText('Tuned and locked at 498 MHz');
  const picker = page.getByTestId('device-picker');
  await expect(picker).toContainText('Demo DVB-T2 tuner');
  await picker.getByRole('button', { name: 'Change' }).click();
  await expect(picker.getByRole('list', { name: 'Tuners on this machine' }).getByRole('button')).not.toHaveCount(0);
  await picker.getByRole('button', { name: 'Change' }).click();
  const sections = page.getByRole('navigation', { name: 'Adapter sections' });
  await sections.getByRole('link', { name: /^Services/ }).click();
  const services = page.locator('table[data-table="services"]');
  await expect(services.getByText('Demo One')).toBeVisible();
  await expect(services.getByText('Demo Radio')).toBeVisible();
  await expect(services.getByText('Scrambled')).toBeVisible();
  // Search and the Type / Access filters narrow the rows; a stream-less service offers Create stream.
  await page.getByRole('searchbox', { name: 'Search the services' }).fill('radio');
  await expect(services.getByRole('row').filter({ hasText: 'Demo One' })).toHaveCount(0);
  await expect(services.getByRole('row').filter({ hasText: 'Demo Radio' })).toHaveCount(1);
  await page.getByRole('searchbox', { name: 'Search the services' }).fill('');
  await page.getByRole('group', { name: 'Access' }).getByRole('button', { name: /^Scrambled/ }).click();
  await expect(services.getByText('Demo One')).toHaveCount(0);
  await expect(services.getByText('Demo Radio')).toBeVisible();
  await page.getByRole('group', { name: 'Access' }).getByRole('button', { name: /^Any/ }).click();
  await sections.getByRole('link', { name: /^Events/ }).click();
  const events = page.locator('[data-table="events"]');
  await expect(events.getByText('Locked')).toBeVisible();
  await expect(events.getByText('Info').first()).toBeVisible();

  await page.goto('/#/adapters/+devices');
  const dev = page.locator('tr[data-device="2/0"]');
  await expect(dev.getByText('Not accessible')).toBeVisible();
  await expect(dev.getByText(/video group/).first()).toBeVisible();
  await expect(page.locator('tr[data-device="0/0"]').getByRole('link', { name: 'Terrestrial demo', exact: true })).toBeVisible();
});

test('an untouched new-adapter form has no unsaved changes; an edit does', async ({ page }) => {
  await login(page, 'admin');
  const asked: string[] = [];
  page.on('dialog', (d) => {
    asked.push(d.message());
    void d.dismiss();
  });
  await page.goto('/#/adapters/+new');
  const tuners = page.getByRole('radiogroup', { name: 'Tuners found on this machine' });
  // The form picks a free tuner and an id by itself: that is its starting point, not an edit.
  await expect(tuners.getByRole('radio', { checked: true })).toHaveCount(1);
  await expect(page.getByLabel(/^ID/)).toHaveValue('dvbt2-498');
  const bar = page.getByRole('region', { name: 'Unsaved changes' });
  await expect(bar).toContainText('New adapter');
  await expect(bar).not.toContainText('change');
  await bar.getByRole('link', { name: 'Cancel' }).click();
  await expect(page).toHaveURL(/#\/adapters$/);
  expect(asked).toEqual([]);

  // A real edit counts, and leaving then asks first (the dismissed question keeps the page).
  await page.goto('/#/adapters/+new');
  await expect(tuners.getByRole('radio', { checked: true })).toHaveCount(1);
  await page.getByLabel('Frequency').fill('506');
  await expect(bar).toContainText('change');
  await bar.getByRole('link', { name: 'Cancel' }).click();
  await expect.poll(() => asked.length).toBe(1);
  expect(asked[0]).toContain('Discard your unsaved changes');
  await expect(page).toHaveURL(/#\/adapters\/\+new$/);
});

test('an adapter and a DVB stream are made through the editors', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/+new');
  // One form, no tabs: the tuner, the delivery system with its fields, the name.
  await expect(page.getByRole('navigation', { name: 'Adapter sections' })).toHaveCount(0);
  const tuners = page.getByRole('radiogroup', { name: 'Tuners found on this machine' });
  // The free tuners show; those in use (t1, s1, another program) only on request.
  await expect(tuners.locator('[data-device="3/0"]')).toContainText('Free');
  await expect(tuners.locator('[data-device="0/0"]')).toHaveCount(0);
  await page.getByRole('button', { name: /^Show \d+ in use$/ }).click();
  await expect(tuners.locator('[data-device="0/0"]')).toContainText('Used by t1');
  await expect(tuners.locator('[data-device="6/0"]')).toContainText('In use by tvheadend (4242)');
  // The third tuner of the quad card.
  await tuners.locator('[data-device="5/0"]').getByRole('radio').check();
  await expect(tuners.locator('[data-device="5/0"]')).toContainText('Tuner 3 of 4');
  // The id follows the choice of system and frequency until it is typed by hand.
  const id = page.getByLabel(/^ID/);
  await expect(id).toHaveValue('dvbt2-498');
  // DVB-C is first-class next to satellite and terrestrial: frequency, symbol rate and QAM.
  await page.getByRole('group', { name: 'Delivery system' }).getByRole('button', { name: 'DVB-C', exact: true }).click();
  await expect(id).toHaveValue('dvbc-346');
  await page.getByLabel('Frequency').fill('354');
  await expect(id).toHaveValue('dvbc-354');
  await id.fill('c1');
  await page.getByLabel('Frequency').fill('346');
  await expect(id).toHaveValue('c1');
  await page.getByLabel('Name', { exact: true }).fill('Cable demo');
  await expect(id).toHaveValue('c1');
  await page.getByLabel('Symbol rate').fill('6875');
  await page.getByRole('group', { name: 'Modulation' }).getByRole('button', { name: '64-QAM' }).click();
  await page.getByRole('button', { name: 'Create adapter' }).click();
  const adapterReview = page.getByRole('dialog', { name: 'Create adapter' });
  await expect(adapterReview.getByRole('group', { name: 'Changes' })).toContainText('"id": "c1"');
  await adapterReview.getByRole('button', { name: /^Create adapter/ }).click();
  await expect(page.getByRole('heading', { name: 'Cable demo' })).toBeVisible();
  // The tuner is named by its card and its place on the card, not by the card alone.
  const madeAdapter = fileConfig().adapters?.find((a) => a.id === 'c1') as unknown as Record<string, unknown> & Adapter;
  expect(madeAdapter.tune.system).toBe('dvbc');
  expect(madeAdapter).toMatchObject({ adapter: 5, device_path: '/sys/devices/pci0000:00/0000:00:1c.4/0000:08:00.0', device_index: 2 });

  // A DVB stream from a service of the terrestrial adapter: the wizard starts at its Outputs step
  // with the service as the source.
  await page.goto('/#/adapters/t1/services');
  await page.locator('table[data-table="services"] tr', { hasText: 'Demo Radio' }).getByRole('button', { name: 'Create stream' }).click();
  const wizard = page.getByRole('region', { name: 'New stream', exact: true });
  const step = page.locator('.step:not([hidden])');
  await expect(step.getByRole('switch', { name: /^HTTP-TS/ })).toBeChecked();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await expect(step.getByLabel(/^ID/)).toHaveValue('demo-radio');
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByRole('button', { name: 'Create stream' }).click();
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

test('edit an adapter in place: tuning on Overview, reception next to the live signal and demux, one save', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/s1/tuning');
  // The signal of the tuner is on screen next to the reception settings and the demux filters.
  const signal = page.getByRole('region', { name: 'Signal now' });
  await expect(signal).toContainText('C/N');
  await expect(page.getByText('Demux filters now')).toBeVisible();
  // Lock timeout sits under More options of Reception (closed, so inert, until opened).
  await openAdvanced(page);
  await page.getByLabel(/^Lock timeout/).fill('45');
  // The transponder is on Overview; one save covers both tabs.
  await page.getByRole('navigation', { name: 'Adapter sections' }).getByRole('link', { name: /^Overview/ }).click();
  await page.getByLabel('Symbol rate').fill('27501');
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
  await page.getByRole('navigation', { name: 'Adapter sections' }).getByRole('link', { name: /^Reception/ }).click();
  await expect(page.getByText('Demux filters now')).toBeVisible();
});

test('inline tune under the row: frequency, symbol rate and modulation go through the review dialog', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters');
  const row = page.locator('[data-adapter="c1"]');
  // The name is the title of the row; the frequency is not.
  await expect(row.getByRole('link', { name: 'Cable demo', exact: true })).toBeVisible();
  await expect(row.getByText('346 MHz', { exact: true })).toBeVisible();
  await expect(row.getByText(/6875 kS\/s/)).toBeVisible();
  await expect(row.getByText(/64-QAM/)).toBeVisible();

  await row.getByRole('button', { name: /^Edit tuning/ }).click();
  const card = page.locator('[data-adapter-edit="c1"]');
  await card.getByLabel('Frequency (MHz)').fill('354');
  await card.getByLabel('Symbol rate (kS/s)').fill('6900');
  await card.getByRole('group', { name: 'Modulation' }).getByRole('button', { name: '256-QAM' }).click();
  // Nothing is written before the review dialog is confirmed.
  expect(fileConfig().adapters?.find((a) => a.id === 'c1')?.tune.frequency_mhz).toBe(346);
  await card.getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('354');
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('qam256');
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('Adapter c1 saved.')).toBeVisible();
  const saved = fileConfig().adapters?.find((a) => a.id === 'c1');
  expect(saved?.tune).toMatchObject({ system: 'dvbc', frequency_mhz: 354, symbol_rate: 6900, modulation: 'qam256' });
  await expect(row.getByText('354 MHz', { exact: true })).toBeVisible();
  await expect(row.getByText(/256-QAM/)).toBeVisible();

  // Save & scan stores the change and goes on to the scan wizard of the adapter.
  await row.getByRole('button', { name: /^Edit tuning/ }).click();
  await card.getByLabel('Frequency (MHz)').fill('362');
  await card.getByRole('button', { name: 'Save & scan' }).click();
  await page.getByRole('dialog').getByRole('button', { name: /^Save and scan/ }).click();
  await expect(page).toHaveURL(/#\/adapters\/c1\/scan$/);
  expect(fileConfig().adapters?.find((a) => a.id === 'c1')?.tune.frequency_mhz).toBe(362);
});

test('an adapter that never locked draws no empty charts', async ({ page }) => {
  await login(page, 'admin');
  // c1 has no usable device in the scenario (it cannot be opened), so it never locks.
  await page.goto('/#/adapters/c1');
  await expect(page.getByRole('heading', { name: 'Cable demo' })).toBeVisible();
  await expect(page.getByText('No lock yet. Charts appear once the card locks.')).toBeVisible();
  await expect(page.getByRole('img', { name: /last five minutes/ })).toHaveCount(0);
});

test('every setting of an adapter has a place on its page: a key setting or Advanced', async () => {
  const schema = JSON.parse(readFileSync(join(here, '..', '..', 'schema', 'gammity.schema.json'), 'utf8')) as {
    $defs: { Adapter: { properties: Record<string, unknown> } };
  };
  const inSchema = Object.keys(schema.$defs.Adapter.properties).sort();
  const placed = Object.keys(ADAPTER_PLACEMENT).sort();
  // A new schema field without a place on the page (or a place for a field that is gone) fails here.
  expect(placed).toEqual(inSchema);
  expect(ADAPTER_PLACEMENT.tune).toMatchObject({ tab: 'overview', where: 'key' });
});

test('under More options the tuning tab reaches every other setting of tune, lnb and diseqc', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/s1');
  await expect(page.getByLabel('Frequency')).toBeVisible();
  await expect(page.getByLabel('LNB', { exact: true })).toBeVisible();
  await openAdvanced(page);
  // DVB-S2 settings the key fields leave out, and the DiSEqC switches, under Tuning.
  await expect(page.getByRole('heading', { name: 'Tuning' })).toBeVisible();
  await expect(page.getByLabel(/^FEC/).first()).toBeVisible();
  await expect(page.getByLabel('DiSEqC committed port')).toBeVisible();
  // Reception, T2-MI and the demux filters are on the Reception tab.
  await page.getByRole('navigation', { name: 'Adapter sections' }).getByRole('link', { name: /^Reception/ }).click();
  for (const name of ['Reception', 'T2-MI', 'Demux filters now']) {
    await expect(page.getByRole('heading', { name })).toBeVisible();
  }
  await expect(page.getByLabel(/^Lock timeout/)).toBeVisible();
});

test('the scan wizard creates two streams in one config change and reports a taken id first', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/t1/scan');
  await page.getByRole('button', { name: 'Start scan' }).click();
  await expect(page.getByText('Scan finished')).toBeVisible({ timeout: 30_000 });

  // The transponder the NIT announces is listed (not visited) and is free: no adapter is tuned to it.
  await page.getByText('Announced transponders').click();
  const announced = page.locator('table[data-table="scan-announced"]');
  await expect(announced.getByRole('row').filter({ hasText: '506' })).toContainText('Free');
  await expect(announced.getByRole('button', { name: 'Add adapter here' })).toBeVisible();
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
  await expect(page.getByText('In stream demo-one')).toBeVisible();
  await page.getByRole('checkbox', { name: 'Select Demo One' }).check();
  await page.getByRole('button', { name: 'Choose outputs' }).click();
  await page.getByRole('button', { name: 'Review the streams' }).click();
  await expect(page.locator('[data-notes]').getByText(/stream id demo-one is already taken, so this stream becomes demo-one-2/)).toBeVisible();
  const taken = fileConfig().streams?.length ?? 0;
  expect(taken).toBe(streamsBefore + 2);
});

test('scan result: transponders in order, search across all, what is already received, saved scans and CSV', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/t1/scan');
  // Following the network visits 498 and the 506 its NIT announces; streams read from t1, so the
  // operator agrees to interrupt them first.
  await page.getByRole('radio', { name: /Follow the network/ }).check();
  await page.getByText('Interrupt these streams for the scan').click();
  await page.getByRole('button', { name: 'Start scan' }).click();
  await expect(page.getByText('Scan finished')).toBeVisible({ timeout: 60_000 });
  await page.getByRole('button', { name: 'Choose services' }).click();

  const tps = page.locator('table[data-table="scan-transponders"]');
  const freqs = await tps.locator('tbody tr').allInnerTexts();
  expect(freqs).toHaveLength(2);
  expect(freqs[0]).toContain('498 MHz');
  expect(freqs[0]).toContain('Tuned on t1');
  expect(freqs[1]).toContain('506 MHz');
  expect(freqs[1]).toContain('Free');

  // The streams of t1 are marked on 498 only: 506 has a service with the same number.
  const services = page.locator('table[data-table="scan-services"]');
  await expect(services.getByRole('row').filter({ hasText: 'Demo One' })).toContainText('In stream demo-one');

  // Searching looks through both transponders; picking a hit opens its transponder and marks it.
  await page.getByPlaceholder(/Search every transponder/).fill('other two');
  const hits = page.locator('table[data-table="scan-search"]');
  await expect(hits.getByRole('row').filter({ hasText: 'Other Two' })).toContainText('506 MHz');
  await hits.getByRole('button', { name: 'Other Two' }).click();
  await expect(services.getByRole('row').filter({ hasText: 'Other Two' })).toHaveClass(/hit/);
  await expect(services.getByRole('row').filter({ hasText: 'Other One' })).toContainText('Not used');

  // The CSV of the whole result: one row per service, with a byte order mark.
  const download = page.waitForEvent('download');
  await page.getByRole('button', { name: 'Export CSV' }).click();
  const file = await download;
  expect(file.suggestedFilename()).toMatch(/^scan-t1-\d{4}-\d{2}-\d{2}\.csv$/);
  const csv = readFileSync((await file.path()) as string, 'utf8');
  expect(csv.charCodeAt(0)).toBe(0xfeff);
  expect(csv).toContain('Other Two');
  expect(csv).toContain('Demo One');
  expect(csv.trim().split('\r\n').length).toBe(1 + 6);

  // Every finished scan is saved on the server: a newer scan takes the live slot, the earlier
  // result stays in the list and opens with all its services; streams can be made from it.
  await page.goto('/#/adapters');
  await page.goto('/#/adapters/t1/scan');
  await page.getByRole('button', { name: 'Start scan' }).click();
  await expect(page.getByText('Scan finished')).toBeVisible({ timeout: 30_000 });
  await page.goto('/#/adapters/+scans');
  const saved = page.locator('table[data-table="saved-scans"]');
  const six = saved.getByRole('row').filter({ has: page.getByRole('cell', { name: '6', exact: true }) }).first();
  await expect(six).toBeVisible();
  const savedId = (await six.getAttribute('data-saved-scan')) as string;
  expect(savedId).toMatch(/^t1-\d{8}T\d{6}Z/);
  await expect(six).toContainText('498 to 506 MHz');
  await expect(six).toContainText('Terrestrial demo');

  // The CSV of a saved scan comes from the list.
  const listed = page.waitForEvent('download');
  await six.getByRole('button', { name: 'Export CSV' }).click();
  const listedFile = await listed;
  expect(listedFile.suggestedFilename()).toMatch(/^scan-t1-\d{4}-\d{2}-\d{2}\.csv$/);
  expect(readFileSync((await listedFile.path()) as string, 'utf8').trim().split('\r\n').length).toBe(1 + 6);

  // Open it: both transponders, services to choose, and a preview of the streams made from it.
  await six.getByRole('link', { name: 'Open' }).click();
  await expect(page.getByText(/Saved result from/)).toBeVisible();
  await expect(page.locator('table[data-table="scan-transponders"]').getByRole('row')).toHaveCount(3);
  const previewed = page.waitForResponse((r) => r.url().includes('/adapters/t1/scan/streams') && r.request().method() === 'POST');
  await page.getByRole('checkbox', { name: 'Select Demo One' }).check();
  await page.getByRole('button', { name: 'Choose outputs' }).click();
  await page.getByRole('button', { name: 'Review the streams' }).click();
  const reply = await previewed;
  expect(reply.request().postDataJSON()).toMatchObject({ scan: savedId, write: false });
  expect(reply.status()).toBe(200);

  // Removing it takes the file off the server.
  await page.goto('/#/adapters/+scans');
  const again = page.locator(`[data-saved-scan="${savedId}"]`);
  await again.getByRole('button', { name: /^Remove/ }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Remove' }).click();
  await expect(again).toHaveCount(0);
});

test('an observer sees the adapters but no controls to change them', async ({ browser }) => {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, 'observer');
  await page.goto('/#/adapters/t1');
  await expect(page.getByRole('heading', { name: 'Terrestrial demo' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Restart adapter' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Scan for services' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Delete', exact: true })).toHaveCount(0);
  await context.close();
});

test('an adapter is deleted from its row menu; one that streams read from says which and offers them', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters');
  // t1 feeds the streams made from its services: the delete is refused before any review, with
  // a link to each stream.
  await page.locator('[data-adapter="t1"]').getByRole('button', { name: 'More for Terrestrial demo' }).click();
  await page.getByRole('menuitem', { name: 'Delete adapter' }).click();
  const blocked = page.getByRole('dialog', { name: 'Adapter Terrestrial demo is in use' });
  await expect(blocked).toContainText('cannot be deleted yet');
  const users = blocked.getByRole('list', { name: 'Streams that read from Terrestrial demo' });
  await expect(users.getByText('demo-radio', { exact: true })).toBeVisible();
  await users.getByRole('listitem').filter({ hasText: 'demo-radio' }).getByRole('link', { name: 'Open stream' }).click();
  await expect(page).toHaveURL(/#\/streams\/demo-radio\/inputs$/);
  expect(fileConfig().adapters?.some((a) => a.id === 't1')).toBe(true);

  // c1 has no streams: the review shows what goes, and confirming removes it from the file.
  await page.goto('/#/adapters');
  await page.locator('[data-adapter="c1"]').getByRole('button', { name: /^More for / }).click();
  await page.getByRole('menuitem', { name: 'Delete adapter' }).click();
  const review = page.getByRole('dialog', { name: 'Delete adapter c1' });
  await expect(review).toContainText('No stream reads from it');
  await review.getByRole('button', { name: /^Delete adapter/ }).click();
  await expect(page.getByText('Adapter Cable demo deleted.')).toBeVisible();
  await expect(page.locator('[data-adapter="c1"]')).toHaveCount(0);
  expect(fileConfig().adapters?.some((a) => a.id === 'c1')).toBe(false);
});

test('the adapter page has a delete button too', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/adapters/s1');
  await expect(page.getByRole('heading', { name: 'Satellite demo' })).toBeVisible();
  await page.getByRole('button', { name: 'More actions' }).click();
  await page.getByRole('menuitem', { name: 'Delete', exact: true }).click();
  // No stream reads from s1 in this run: the review opens, and closing it keeps the adapter.
  const review = page.getByRole('dialog', { name: 'Delete adapter s1' });
  await expect(review).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(review).toHaveCount(0);
  expect(fileConfig().adapters?.some((a) => a.id === 's1')).toBe(true);
});
