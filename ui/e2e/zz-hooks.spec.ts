// Named zz- so it runs after the other specs: it seeds one stream and one script endpoint through
// the API and removes both at the end. Settings, Hooks: a hook is added with its type and address
// only (the name and the signing secret are made for it), scripts are visibly the insecure option
// and cannot be switched on from the dashboard, an input is bound to a hook in its More options,
// and the status block says what uses each hook.
// The e2e server runs with scripts off, which is what most of these specs are about.

import { expect, test, type APIRequestContext, type Page } from './test';
import { PORT } from './worker';
import { configInFile, login, reviewAndSave } from './helpers';
import { pick } from './pick';

const PASSWORD = 'e2e-password-1';
const port = PORT;
const STREAM = 'hooked';

async function admin(playwright: { request: { newContext: (o: { baseURL: string }) => Promise<APIRequestContext> } }) {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const reply = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await reply.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const rev = async () => {
    const read = (await (await api.get('/api/v1/config')).json()) as { revision: string; data?: { status?: { revision: string } } };
    return read.revision ?? read.data?.status?.revision;
  };
  return { api, csrf, rev };
}

/** Replaces `hooks` in the config through the API (the file is what the dashboard saved last). */
async function setHooks(playwright: Parameters<typeof admin>[0], hooks: unknown, drop?: string) {
  const { api, csrf, rev } = await admin(playwright);
  const full = configInFile();
  if (hooks) full.hooks = hooks;
  else delete full.hooks;
  if (drop) full.streams = (full.streams ?? []).filter((s: { id: string }) => s.id !== drop);
  const reply = await api.put('/api/v1/config', { data: full, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(reply.ok(), await reply.text()).toBe(true);
  await api.dispose();
}

test.beforeAll(async ({ playwright, gammity }, testInfo) => {
  await gammity.forFile(testInfo.file);
  const { api, csrf, rev } = await admin(playwright);
  const stream = {
    id: STREAM,
    name: 'Hooked channel',
    inputs: [{ type: 'hls', id: 'main', url: 'http://127.0.0.1:9/live/index.m3u8' }],
    outputs: [
      { type: 'http_ts', id: 'ts' },
      { type: 'rtmp', id: 'push', url: 'rtmp://127.0.0.1:9/live', key: 'e2e-not-a-real-key' },
    ],
  };
  const reply = await api.post('/api/v1/streams', { data: stream, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(reply.ok(), await reply.text()).toBe(true);
  await api.dispose();
  // A script endpoint that exists while scripts are off on this server.
  await setHooks(playwright, { endpoints: [{ type: 'epg_fetch', id: 'scripted', exec: { file: 'guide.py' } }] });
});

test.afterAll(async ({ playwright }) => {
  await setHooks(playwright, undefined, STREAM);
});

const hooksInFile = () => ((configInFile().hooks ?? {}) as { endpoints?: Record<string, unknown>[] }).endpoints ?? [];

/** The drawer of an input, with its More options open. */
async function openInput(page: Page) {
  await page.goto(`/#/streams/${STREAM}/inputs`);
  await page.getByRole('button', { name: 'Edit input main' }).click();
  const drawer = page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });
  await drawer.getByRole('button', { name: /^More options/ }).click();
  return drawer;
}

test('without a hook an input only points to Settings, Hooks', async ({ page }) => {
  await login(page, 'admin');
  const drawer = await openInput(page);
  const pointer = drawer.getByText(/add the hook in/);
  await expect(pointer).toBeVisible();
  await expect(pointer.getByRole('link', { name: 'Settings, Hooks' })).toHaveAttribute('href', '#/settings/hooks');
  await expect(drawer.getByText('Get the address from a hook', { exact: true })).toHaveCount(0);
});

test('with scripts off the dashboard says so and offers no script', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/hooks');
  await expect(page.getByRole('heading', { name: 'Hook endpoints' })).toBeVisible();
  // The intro of the section, and the second line that points to Alerts and Access.
  await expect(page.getByText('A hook never slows a stream down.')).toBeVisible();
  const see = page.getByText(/To be told about events, see/);
  await expect(see.getByRole('link', { name: 'Alerts' })).toHaveAttribute('href', '#/settings/alerts');
  await expect(see.getByRole('link', { name: 'Access' })).toHaveAttribute('href', '#/settings/access');

  // The block "Local scripts": read-only, with how to turn it on in the file.
  const scripts = page.getByRole('group', { name: 'Local scripts' });
  await expect(scripts.getByText('Disabled.')).toBeVisible();
  await expect(scripts.getByText('settings.hook_scripts.enabled')).toBeVisible();
  await expect(scripts.getByText('Insecure: a script runs with the rights of gammity.')).toBeVisible();
  await expect(scripts.getByRole('checkbox')).toHaveCount(0);
  await expect(scripts.getByRole('switch')).toHaveCount(0);

  // A script endpoint that exists anyway: marked insecure, and it says it will not run.
  const status = page.getByRole('region', { name: 'Hook status' });
  const row = status.locator('[data-hook="scripted"]');
  await expect(row.getByText('Insecure', { exact: true })).toBeVisible();
  await expect(row.getByText('Will not run: scripts are off on this server')).toBeVisible();
  await expect(row.getByText('Cannot start')).toBeVisible();

  // A new hook offers no script, not even under its More options.
  await page.getByRole('button', { name: 'Add hook' }).click();
  const card = page.getByRole('region', { name: 'hook 2' });
  await expect(card).toBeVisible();
  await expect(card.getByText('Run a script instead of calling an address')).toHaveCount(0);
});

test('a hook is added with its type and address; the name and the signing secret are made', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/hooks');
  await page.getByRole('button', { name: 'Add hook' }).click();
  const card = page.getByRole('region', { name: 'hook 2' });
  await expect(card.getByText('Get the address of an input: resolve')).toBeVisible();
  // Only the address and the secret are asked; the secret is shown once, with a copy button.
  await expect(card.getByLabel('Address to call')).toBeVisible();
  await expect(card.getByText('Generated, shown this once')).toBeVisible();
  await expect(card.getByRole('button', { name: 'Copy', exact: true })).toBeVisible();

  await card.getByLabel('Address to call').fill('http://127.0.0.1:9/resolve');
  await card.getByText('More options').click();
  await expect(card.getByLabel('Name')).toHaveValue('resolve');
  await expect(card.getByText('Run a script instead of calling an address')).toHaveCount(0);
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();

  const saved = hooksInFile().find((e) => e.id === 'resolve');
  expect(saved).toMatchObject({ type: 'input_resolve', url: 'http://127.0.0.1:9/resolve' });
  expect(typeof saved?.secret === 'string' && saved.secret.length >= 16 && saved.secret !== '***').toBe(true);

  // Nothing uses it yet.
  const status = page.getByRole('region', { name: 'Hook status' });
  await expect(status.locator('[data-hook="resolve"]')).toContainText('Not used yet');
  await expect(status.locator('[data-hook="resolve"]')).toContainText('No input uses it yet');
});

test('an input is bound to the hook in its More options and the status shows what uses it', async ({ page }) => {
  await login(page, 'admin');
  const drawer = await openInput(page);
  await expect(drawer.getByText(/add the hook in/)).toHaveCount(0);
  await drawer.getByRole('switch', { name: 'Get the address from a hook' }).click();
  await drawer.getByRole('combobox', { name: 'Get the address from' }).click();
  await page.getByRole('option', { name: /^resolve/ }).click();
  await drawer.getByRole('button', { name: 'Add param' }).click();
  await drawer.getByRole('textbox', { name: /name 1/i }).fill('channel');
  await drawer.getByRole('textbox', { name: /value 1/i }).fill('news-hd');
  await drawer.getByRole('button', { name: 'Done' }).click();
  await reviewAndSave(page);

  await expect
    .poll(() => {
      const stream = ((configInFile().streams ?? []) as { id: string; inputs: { resolve?: unknown }[] }[]).find((s) => s.id === STREAM);
      return stream?.inputs[0].resolve;
    })
    .toEqual({ hook: 'resolve', params: { channel: 'news-hd' } });

  // The input row says where its address comes from, and why it has none.
  const rowText = page.getByText(/^Address from hook resolve/);
  await expect(rowText).toBeVisible();

  // The hook's status names the input that uses it.
  await page.goto('/#/settings/hooks');
  const row = page.getByRole('region', { name: 'Hook status' }).locator('[data-hook="resolve"]');
  await expect(row.getByRole('link', { name: `${STREAM}/main` })).toHaveAttribute('href', `#/streams/${STREAM}`);
  // The hook cannot be reached (nothing listens on that port): the input shows it failed.
  await expect(row).not.toContainText('Not used yet');
});

test('an EPG source can be fetched through a hook, and the other source fields give way', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/epg/sources/+new');
  await page.getByLabel('Type', { exact: true }).selectOption('hook');
  await expect(page.getByText('No hook delivers a guide yet')).toBeVisible();
  await expect(page.getByLabel('Ask again every (seconds)')).toBeVisible();
  await expect(page.getByText('Values sent to the hook')).toBeVisible();
  await expect(page.getByText('XMLTV URL', { exact: true })).toHaveCount(0);
  await page.getByLabel('Type', { exact: true }).selectOption('xmltv');
  await expect(page.getByText('No hook delivers a guide yet')).toHaveCount(0);
});

/** The drawer of the RTMP push output, with its More options open. */
async function openOutput(page: Page) {
  await page.goto(`/#/streams/${STREAM}/outputs`);
  await page.getByRole('button', { name: 'Edit output push' }).click();
  const drawer = page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });
  await drawer.getByRole('button', { name: /^More options/ }).click();
  return drawer;
}

// These three run after the input specs above: the hook they add is the third one.
test('without an output hook an output only points to Settings, Hooks', async ({ page }) => {
  await login(page, 'admin');
  const drawer = await openOutput(page);
  const pointer = drawer.getByText(/add the hook in/);
  await expect(pointer).toBeVisible();
  await expect(pointer.getByRole('link', { name: 'Settings, Hooks' })).toHaveAttribute('href', '#/settings/hooks');
  await expect(drawer.getByText('Get the address and key from a hook', { exact: true })).toHaveCount(0);
});

test('a hook for the address or key of a push output is added with its address only', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/hooks');
  await pick(page, page.getByRole('combobox', { name: 'Type of the new hook' }), /^Address or key of a push output/);
  await page.getByRole('button', { name: 'Add hook' }).click();
  const card = page.getByRole('region', { name: 'hook 3' });
  await expect(card.getByLabel('Address to call')).toBeVisible();
  await expect(card.getByText('Generated, shown this once')).toBeVisible();
  await card.getByLabel('Address to call').fill('http://127.0.0.1:9/destination');
  await card.getByText('More options').click();
  await expect(card.getByLabel('Name')).toHaveValue('destination');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  const saved = hooksInFile().find((e) => e.id === 'destination');
  expect(saved).toMatchObject({ type: 'output_resolve', url: 'http://127.0.0.1:9/destination' });
  expect(typeof saved?.secret === 'string' && saved.secret.length >= 16 && saved.secret !== '***').toBe(true);
  await expect(page.getByRole('region', { name: 'Hook status' }).locator('[data-hook="destination"]')).toContainText('No output uses it yet');
});

test('an RTMP output is bound to the hook and its row says where the address comes from', async ({ page }) => {
  await login(page, 'admin');
  const drawer = await openOutput(page);
  await expect(drawer.getByText(/add the hook in/)).toHaveCount(0);
  await drawer.getByRole('switch', { name: 'Get the address and key from a hook' }).click();
  await drawer.getByRole('combobox', { name: 'Get the address and key from' }).click();
  await page.getByRole('option', { name: /^destination/ }).click();
  await drawer.getByRole('button', { name: 'Done' }).click();
  await reviewAndSave(page);
  await expect
    .poll(() => {
      const stream = ((configInFile().streams ?? []) as { id: string; outputs: { id: string; resolve?: unknown }[] }[]).find((x) => x.id === STREAM);
      return stream?.outputs.find((o) => o.id === 'push')?.resolve;
    })
    .toEqual({ hook: 'destination' });
  await expect(page.locator('[data-hook-line="destination"]')).toContainText('From hook destination');
  // The hook's status names the output that uses it.
  await page.goto('/#/settings/hooks');
  const row = page.getByRole('region', { name: 'Hook status' }).locator('[data-hook="destination"]');
  await expect(row.getByRole('link', { name: `${STREAM}/push` })).toBeVisible();
});
