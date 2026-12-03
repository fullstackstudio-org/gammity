// Saving without review (`ui.review_changes` off, the default of a new install) on a Settings form
// and in the bulk editor: Save writes at once, the message offers Undo and Details, and only a
// change with a wide impact or a removal asks first. serve.mjs turns review on for the other specs;
// this one turns it off and back on. Named zz- so it runs after the other bulk specs.

import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { configInFile, login, streamsInFile } from './helpers';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const PASSWORD = 'e2e-password-1';
const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);
const IDS = ['ds-a', 'ds-b'];

async function admin(playwright: { request: { newContext: (o: { baseURL: string }) => Promise<APIRequestContext> } }) {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const reply = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await reply.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const rev = async () => ((await (await api.get('/api/v1/config')).json()) as { revision: string }).revision;
  return { api, csrf, rev };
}

/** Sets `ui.review_changes` (and optionally `logging.level`) through a full config write. */
async function setConfig(api: APIRequestContext, csrf: string, review: boolean, level?: string) {
  const got = (await (await api.get('/api/v1/config')).json()) as { data: { config: Record<string, unknown> }; revision: string };
  const config = got.data.config as { ui?: Record<string, unknown>; logging?: Record<string, unknown> };
  config.ui = { ...(config.ui ?? {}), review_changes: review };
  if (level) config.logging = { ...(config.logging ?? {}), level };
  const put = await api.put('/api/v1/config', { data: config, headers: { 'X-CSRF-Token': csrf, 'If-Match': got.revision } });
  expect(put.ok(), await put.text()).toBe(true);
}

test.beforeAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  for (const id of IDS) {
    const data = {
      id,
      name: `Direct ${id}`,
      inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true }],
      outputs: [{ type: 'http_ts', id: 'ts' }],
    };
    const reply = await api.post('/api/v1/streams', { data, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
    expect(reply.ok(), await reply.text()).toBe(true);
  }
  await setConfig(api, csrf, false, 'info');
  await api.dispose();
});

test.afterAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  await api.post('/api/v1/bulk/streams', { data: { action: 'delete', ids: IDS }, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  await setConfig(api, csrf, true);
  await api.dispose();
});

/** Ticks the two streams on the list and opens the bulk editor page from the selection bar. */
async function openEditor(page: Page) {
  await page.goto('/#/streams');
  for (const id of IDS) await page.getByRole('checkbox', { name: `Select Direct ${id}` }).check();
  await page.getByRole('region', { name: 'Actions for the selection' }).getByRole('link', { name: 'Edit 2 streams…' }).click();
  await expect(page.getByRole('region', { name: 'Selected streams' })).toContainText('Direct ds-a');
}

/** Records the writes (no reads, no plans) the page sends. */
function writes(page: Page): string[] {
  const out: string[] = [];
  page.on('request', (r) => {
    if (r.method() !== 'GET' && !r.url().endsWith('/plan') && !r.url().includes('/auth/')) out.push(`${r.method()} ${new URL(r.url()).pathname}`);
  });
  return out;
}

test('settings with review off: Save writes at once, Details shows the diff, Undo puts the old value back', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/system');
  await expect(page.getByRole('heading', { name: 'Logging', exact: true })).toBeVisible();
  const sent = writes(page);
  await page.getByLabel(/^Level/).selectOption('debug');
  await page.getByRole('button', { name: 'Save', exact: true }).click();

  // No review dialog: the change is written and the message offers Undo and Details.
  const toast = page.getByRole('status').filter({ hasText: /^\s*Saved/ }).last();
  await expect(toast.getByRole('button', { name: 'Undo' })).toBeVisible();
  await expect(toast.getByRole('button', { name: 'Details' })).toBeVisible();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect.poll(() => configInFile().logging?.level).toBe('debug');
  expect(sent).toEqual(['PUT /api/v1/config']);

  // Undo restores the version from before (with If-Match on the version just written).
  await toast.getByRole('button', { name: 'Undo' }).click();
  await expect(page.getByText('Change undone.')).toBeVisible();
  await expect.poll(() => configInFile().logging?.level).toBe('info');
  // The form shows the restored value again.
  await expect(page.getByLabel(/^Level/)).toHaveValue('info');

  // Details shows what was written, read-only.
  await page.getByLabel(/^Level/).selectOption('warn');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByRole('status').filter({ hasText: /^\s*Saved/ }).last().getByRole('button', { name: 'Details' }).click();
  const details = page.getByRole('dialog', { name: 'The saved change' });
  await expect(details).toContainText('warn');
  await details.getByRole('button', { name: 'Done' }).click();
  await expect(details).toHaveCount(0);
  await expect.poll(() => configInFile().logging?.level).toBe('warn');
  await page.getByLabel(/^Level/).selectOption('info');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => configInFile().logging?.level).toBe('info');
});

test('settings with review off: "Pin defaults" is still reviewed before it is saved', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/system');
  await expect(page.getByRole('heading', { name: 'Logging', exact: true })).toBeVisible();
  await page.locator('[data-pin-defaults]').click();
  const filled = await page.getByText(/filled with (its|their) default/).count();
  test.skip(filled === 0, 'every setting of this section is set already');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const review = page.getByRole('dialog', { name: 'Review the changes' });
  await expect(review).toBeVisible();
  await review.getByRole('button', { name: 'Back to editing' }).click();
  await page.getByRole('button', { name: 'Revert' }).click();
});

test('bulk edit with review off: a change that restarts nothing is saved at once, with Undo', async ({ page }) => {
  await login(page, 'admin');
  await openEditor(page);
  const drawer = page.locator('.editor');
  await drawer.locator('summary', { hasText: 'Metadata' }).click();
  await drawer.getByLabel('Description', { exact: true }).selectOption('set');
  await drawer.getByLabel('Description value').fill('Saved directly');
  const sent = writes(page);
  await drawer.getByRole('button', { name: /^Save 1 operation/ }).click();

  const toast = page.getByRole('status').filter({ hasText: /^\s*2 streams changed/ }).last();
  await expect(toast.getByRole('button', { name: 'Undo' })).toBeVisible();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect(sent).toEqual(['POST /api/v1/bulk/streams']);
  const described = () => IDS.map((id) => streamsInFile().find((s) => s.id === id)?.description);
  await expect.poll(described).toEqual(['Saved directly', 'Saved directly']);

  await toast.getByRole('button', { name: 'Undo' }).click();
  await expect(page.getByText('Change undone.')).toBeVisible();
  await expect.poll(described).toEqual([undefined, undefined]);
});

test('bulk edit with review off: removing outputs asks first', async ({ page }) => {
  await login(page, 'admin');
  await openEditor(page);
  const drawer = page.locator('.editor');
  await drawer.getByLabel('Remove outputs', { exact: true }).selectOption('http_ts');
  await drawer.getByRole('button', { name: /^Save 1 operation/ }).click();
  const confirm = page.getByRole('dialog', { name: /^Remove 1 entry\?/ });
  await expect(confirm).toContainText('HTTP-TS outputs of 2 streams');
  await confirm.getByRole('button', { name: 'Cancel' }).click();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect(IDS.map((id) => streamsInFile().find((s) => s.id === id)?.outputs?.length)).toEqual([1, 1]);
});
