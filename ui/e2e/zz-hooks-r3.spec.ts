// Named zz- so it runs after the other specs: hooks round 3 in the dashboard. A hook is added with
// its kind and address only, and each binding sits under More options of the place it steers: the
// inputs of a stream (with two or more), its ad markers, the exporter of an alert and the Hooks
// status that names what uses a hook and tests it. Provisioning gets its second kind of source.
// A plain HTTP server on a loopback port stands in for every hook; it answers "no opinion".

import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { expect, test, type APIRequestContext, type Locator } from './test';
import { PORT } from './worker';
import { configInFile, login, reviewAndSave } from './helpers';
import { pick } from './pick';

const PASSWORD = 'e2e-password-1';
const TWO = 'sel-two';
const ONE = 'sel-one';

let mock: Server;
let mockUrl = '';
/** Where screenshots go when `SHOTS` names a folder (the lead's review of the changed screens). */
const shots = process.env.SHOTS;

async function admin(playwright: { request: { newContext: (o: { baseURL: string }) => Promise<APIRequestContext> } }) {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${PORT}` });
  const reply = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await reply.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const rev = async () => {
    const read = (await (await api.get('/api/v1/config')).json()) as { revision: string; data?: { status?: { revision: string } } };
    return read.revision ?? read.data?.status?.revision;
  };
  return { api, csrf, rev };
}

/** Writes the config file's content back with `change` applied (the file is what the dashboard saved last). */
async function edit(playwright: Parameters<typeof admin>[0], change: (config: Record<string, any>) => void) {
  const { api, csrf, rev } = await admin(playwright);
  const full = configInFile();
  change(full);
  const reply = await api.put('/api/v1/config', { data: full, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(reply.ok(), await reply.text()).toBe(true);
  await api.dispose();
}

test.beforeAll(async ({ playwright, gammity }, testInfo) => {
  await gammity.forFile(testInfo.file);
  mock = createServer((req, res) => {
    req.resume();
    req.on('end', () => {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end('{}');
    });
  });
  await new Promise<void>((done) => mock.listen(0, '127.0.0.1', done));
  mockUrl = `http://127.0.0.1:${(mock.address() as AddressInfo).port}`;
  const inputs = (n: number) => Array.from({ length: n }, (_, i) => ({ type: 'hls', id: i === 0 ? 'main' : 'backup', url: `http://127.0.0.1:9/live${i}/index.m3u8` }));
  await edit(playwright, (c) => {
    c.streams = [
      ...(c.streams ?? []),
      { id: TWO, name: 'Two inputs', inputs: inputs(2), outputs: [{ type: 'http_ts', id: 'ts' }] },
      { id: ONE, name: 'One input', inputs: inputs(1), outputs: [{ type: 'http_ts', id: 'ts' }] },
    ];
  });
});

test.afterAll(async ({ playwright }) => {
  await new Promise<void>((done) => mock.close(() => done()));
  await edit(playwright, (c) => {
    c.streams = (c.streams ?? []).filter((s: { id: string }) => s.id !== TWO && s.id !== ONE);
    delete c.hooks;
    delete c.monitoring;
    delete c.provisioning;
    if (c.cluster && Object.keys(c.cluster).length === 0) delete c.cluster;
  });
});

/** Opens a "More options" disclosure unless it is open already (it remembers its state in the browser). */
async function openMore(button: Locator) {
  if ((await button.getAttribute('aria-expanded')) !== 'true') await button.click();
}

const hooksInFile = () => ((configInFile().hooks ?? {}) as { endpoints?: Record<string, unknown>[] }).endpoints ?? [];
const streamInFile = (id: string) => ((configInFile().streams ?? []) as Record<string, any>[]).find((s) => s.id === id);

test('Add hook offers the seven new kinds, and a hook is made with its address only', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/hooks');
  const kinds = page.getByRole('combobox', { name: 'Type of the new hook' });
  await kinds.click();
  for (const word of [
    'Which input to prefer',
    'What to do with an ad break',
    'Where to send a viewer',
    'Names and logos of streams',
    'More detail for an alert',
    'A recording is sealed',
    'Every config change',
  ]) {
    await expect(page.getByRole('option', { name: new RegExp(`^${word}`) })).toBeVisible();
  }
  await page.keyboard.press('Escape');
  await pick(page, kinds, /^Which input to prefer/);
  await page.getByRole('button', { name: 'Add hook' }).click();
  const card = page.getByRole('region', { name: 'hook 1' });
  await expect(card.getByLabel('Address to call')).toBeVisible();
  await expect(card.getByText('Generated, shown this once')).toBeVisible();
  await card.getByLabel('Address to call').fill(`${mockUrl}/select`);
  await card.getByText('More options').click();
  await expect(card.getByLabel('Name')).toHaveValue('select');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  const saved = hooksInFile().find((e) => e.id === 'select');
  expect(saved).toMatchObject({ type: 'input_select', url: `${mockUrl}/select` });
  expect(typeof saved?.secret === 'string' && saved.secret.length >= 16 && saved.secret !== '***').toBe(true);
  // Nothing asks it yet.
  await expect(page.getByRole('region', { name: 'Hook status' }).locator('[data-hook="select"]')).toContainText('No stream asks it yet');
});

test('the other round 3 hooks are seeded for the bindings below', async ({ playwright }) => {
  await edit(playwright, (c) => {
    const make = (type: string, id: string) => ({ type, id, url: `${mockUrl}/${id}` });
    c.hooks.endpoints.push(make('scte35_decide', 'breaks'), make('play_redirect', 'redirect'), make('alert_enrich', 'enrich'), make('record_done', 'recordings'));
    c.monitoring = { exporters: [{ id: 'alerts', type: 'webhook', url: 'https://hook.invalid/alerts' }] };
  });
  expect(hooksInFile().map((e) => e.id)).toEqual(['select', 'breaks', 'redirect', 'enrich', 'recordings']);
});

test('the input hook is offered with two inputs only, under More options of the failover', async ({ page }) => {
  await login(page, 'admin');
  await page.goto(`/#/streams/${ONE}/inputs`);
  await expect(page.getByRole('heading', { name: 'Failover' })).toBeVisible();
  const failover = page.locator('[data-setting="backup"]');
  await openMore(failover.getByRole('button', { name: /^More options/ }));
  await expect(failover.getByText('Start a backup when the input on air degrades')).toBeVisible();
  await expect(page.getByRole('switch', { name: 'Let a hook choose the input' })).toHaveCount(0);

  await page.goto(`/#/streams/${TWO}/inputs`);
  const two = page.locator('[data-setting="backup"]');
  await openMore(two.getByRole('button', { name: /^More options/ }));
  const toggle = page.getByRole('switch', { name: 'Let a hook choose the input' });
  await expect(toggle).toBeVisible();
  await toggle.click();
  await page.getByRole('combobox', { name: 'Ask the hook' }).click();
  await page.getByRole('option', { name: /^select/ }).click();
  if (shots) {
    await page.waitForTimeout(500);
    await page.screenshot({ path: `${shots}/r3-10-inputs-select.png`, fullPage: true });
  }
  await reviewAndSave(page);
  await expect.poll(() => streamInFile(TWO)?.backup?.select).toMatchObject({ hook: 'select' });
});

test('ad breaks are asked of a hook under the ad markers, with the input to show during a break', async ({ page }) => {
  await login(page, 'admin');
  await page.goto(`/#/streams/${TWO}/processing`);
  const section = page.getByRole('region', { name: 'Ad markers (SCTE-35)' });
  await openMore(section.getByRole('button', { name: /^More options/ }));
  await page.getByRole('switch', { name: 'Ad breaks: ask a hook' }).click();
  // One hook of this kind: it is chosen already.
  await expect(page.getByRole('combobox', { name: 'Ask the hook' })).toHaveValue('breaks');
  await page.getByLabel('Input to show during a break').selectOption('backup');
  if (shots) {
    await page.waitForTimeout(500);
    await page.screenshot({ path: `${shots}/r3-10-processing-ad-breaks.png`, fullPage: true });
  }
  await reviewAndSave(page);
  await expect.poll(() => streamInFile(TWO)?.processing?.scte35?.decide).toMatchObject({ hook: 'breaks', slate: 'backup' });
  // "Let operators insert ad breaks" is a different switch: it does not remove the hook.
  await page.goto(`/#/streams/${TWO}/processing`);
  await expect(page.getByRole('switch', { name: 'Let operators insert ad breaks' })).not.toBeChecked();
});

test('an alert exporter asks a hook for more detail, and the hook cannot hold an alert back unless that is switched on', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/alerts');
  const card = page.getByRole('region', { name: 'exporter 1' });
  await card.getByText('More options').first().click();
  await page.getByRole('switch', { name: 'Add details from a hook' }).click();
  await page.getByRole('combobox', { name: 'Ask the hook' }).last().click();
  await page.getByRole('option', { name: /^enrich/ }).click();
  await expect(page.getByRole('switch', { name: 'Let the hook hold back an alert' })).not.toBeChecked();
  if (shots) {
    await page.waitForTimeout(500);
    await page.screenshot({ path: `${shots}/r3-10-exporter-enrich.png`, fullPage: true });
  }
  await reviewAndSave(page);
  await expect
    .poll(() => ((configInFile().monitoring?.exporters ?? []) as Record<string, any>[]).find((e) => e.id === 'alerts')?.enrich)
    .toEqual({ hook: 'enrich' });
});

test('the balancer asks a hook where to send viewers', async ({ page }) => {
  // The server under test is a single node: the cluster section of the config is added to the answer.
  await page.route('**/api/v1/config', async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    json.data.config.cluster = { id: 'n1' };
    return route.fulfill({ response, json });
  });
  await login(page, 'admin');
  await page.goto('/#/nodes/settings');
  const toggle = page.getByRole('switch', { name: 'Ask a hook where to send viewers' });
  await page.getByText('More options', { exact: true }).first().click();
  await expect(toggle).toBeVisible();
  await toggle.click();
  await page.getByRole('combobox', { name: 'Ask the hook' }).click();
  await page.getByRole('option', { name: /^redirect/ }).click();
  if (shots) {
    await page.waitForTimeout(500);
    await page.screenshot({ path: `${shots}/r3-10-balancer-redirect.png`, fullPage: true });
  }
});

test('the hook status says what uses each hook, and a hook can be tested', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/hooks');
  const status = page.getByRole('region', { name: 'Hook status' });
  const select = status.locator('[data-hook="select"]');
  await expect(select).toContainText('Advises which input of a stream to prefer');
  await expect(select.getByRole('link', { name: TWO }).first()).toHaveAttribute('href', `#/streams/${TWO}/inputs`);
  const breaks = status.locator('[data-hook="breaks"]');
  await expect(breaks.getByRole('link', { name: TWO }).first()).toHaveAttribute('href', `#/streams/${TWO}/processing`);
  await expect(status.locator('[data-hook="enrich"]').getByRole('link', { name: 'alerts' }).first()).toBeVisible();
  // Told about everything: a recording hook has a queue and needs no binding.
  await expect(status.locator('[data-hook="recordings"]')).not.toContainText('No stream');

  // One call, aimed at nothing in particular: what came back is shown under the hook.
  await select.getByRole('button', { name: 'Test', exact: true }).click();
  const result = select.locator('[data-test-result="select"]');
  await expect(result).toContainText('Hook select');
  if (shots) {
    await page.waitForTimeout(500);
    await page.screenshot({ path: `${shots}/r3-10-hook-status.png`, fullPage: true });
  }
});

test('Provisioning has a second kind of source that asks for the address only', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByRole('navigation', { name: 'Streams sections' }).getByRole('link', { name: 'Provisioning', exact: true }).click();
  await page.getByRole('button', { name: 'Add source' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Add a source' });
  await dialog.getByRole('radio', { name: /Names and logos from a CMS/ }).click();
  await expect(dialog.getByLabel('Template stream')).toHaveCount(0);
  await dialog.getByLabel('Hook address').fill(`${mockUrl}/names`);
  if (shots) {
    await page.waitForTimeout(500);
    await page.screenshot({ path: `${shots}/r3-10-provisioning-metadata.png` });
  }
  await dialog.getByRole('button', { name: 'Add source' }).click();
  await expect(page.getByText(/^Source .+ added\.$/)).toBeVisible();
  const source = (configInFile().provisioning?.sources ?? [])[0];
  expect(source).toMatchObject({ type: 'metadata' });
  expect(hooksInFile().find((e) => e.id === source.hook)).toMatchObject({ type: 'stream_metadata', url: `${mockUrl}/names` });
  await expect(page.locator(`[data-source="${source.id}"]`)).toBeVisible();
  await expect(page.locator('[data-kind="metadata"]').first()).toContainText('Names and logos from a CMS');
});
