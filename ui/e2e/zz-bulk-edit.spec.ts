// Named zz- so it runs after the other specs: the streams are added through the API first and
// removed at the end, so the other tests keep their two streams.
// The bulk editor page of the streams (#/streams/+bulk): "mixed" values, only touched fields are
// written, the review shows one collapsed diff per stream, and saving is one request.

import { expect, test, type APIRequestContext, type Locator, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const CONFIG = join(here, '.run', 'config.json');
const PASSWORD = 'e2e-password-1';
const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);

interface FileStream {
  id: string;
  description?: string;
  inputs: { id: string; descramble?: unknown }[];
  outputs: { id: string; type: string; cbr_kbps?: number }[];
}
const fileStream = (id: string) => (JSON.parse(readFileSync(CONFIG, 'utf8')) as { streams: FileStream[] }).streams.find((s) => s.id === id);

async function login(page: Page) {
  await page.goto('/');
  await page.getByLabel('User name').fill('admin');
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

async function admin(playwright: { request: { newContext: (o: { baseURL: string }) => Promise<APIRequestContext> } }) {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const reply = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await reply.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const rev = async () => ((await (await api.get('/api/v1/config')).json()) as { revision: string }).revision;
  return { api, csrf, rev };
}

const IDS = ['be-a', 'be-b'];
const input = (descramble?: unknown) => ({
  type: 'file',
  id: 'main',
  path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'),
  loop: true,
  ...(descramble ? { descramble } : {}),
});

test.beforeAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  // be-a has no constant bit rate and opts out of descrambling; be-b has a rate of its own.
  const streams = [
    { id: 'be-a', name: 'Edit A', inputs: [input({ type: 'none' })], outputs: [{ type: 'udp', id: 'u', address: '127.0.0.1', port: 39411 }] },
    { id: 'be-b', name: 'Edit B', inputs: [input()], outputs: [{ type: 'udp', id: 'u', address: '127.0.0.1', port: 39412, cbr_kbps: 5000 }] },
  ];
  for (const data of streams) {
    const reply = await api.post('/api/v1/streams', { data, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
    expect(reply.ok(), await reply.text()).toBe(true);
  }
  await api.dispose();
});

test.afterAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  await api.post('/api/v1/bulk/streams', { data: { action: 'delete', ids: IDS }, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  await api.dispose();
});

const tick = (page: Page, name: string) => page.getByRole('checkbox', { name: `Select ${name}` });
const bar = (page: Page) => page.getByRole('region', { name: 'Actions for the selection' });
const editor = (page: Page) => page.locator('.editor');
/** Picks Leave / Set to / Reset (or Add, On, Off) in the segmented control of a setting. */
const pick = (drawer: Locator, setting: string, choice: string) => drawer.getByRole('group', { name: setting, exact: true }).getByRole('button', { name: choice, exact: true }).click();

/** Ticks the two streams on the list and opens the bulk editor page from the selection bar. */
async function openEditor(page: Page) {
  await page.goto('/#/streams');
  await tick(page, 'Edit A').check();
  await tick(page, 'Edit B').check();
  await bar(page).getByRole('link', { name: 'Edit 2 streams…' }).click();
  await expect(page).toHaveURL(/#\/streams\/\+bulk\?ids=be-a,be-b$/);
  await expect(page.getByRole('region', { name: 'Selected streams' })).toContainText('Edit A');
}

test('bulk edit: mixed values, an output setting and descrambling on two streams, one reviewed save', async ({ page }) => {
  await login(page);
  await openEditor(page);

  const drawer = editor(page);
  await expect(drawer).toBeVisible();
  // The fields show what the streams hold: the two rates differ, so "mixed".
  const cbrRow = drawer.locator('.row', { hasText: 'Constant bit rate' }).first();
  await expect(cbrRow).toContainText('mixed (2 values');
  // Nothing is an operation yet.
  await expect(drawer.getByRole('button', { name: 'Review and save', exact: true })).toBeDisabled();

  await pick(drawer, 'Constant bit rate', 'Set to');
  await drawer.getByLabel('Constant bit rate value').fill('6000');
  await drawer.getByLabel('Descrambling', { exact: true }).selectOption('follow');

  const writes: string[] = [];
  page.on('request', (r) => {
    if (r.method() !== 'GET' && !r.url().endsWith('/plan')) writes.push(`${r.method()} ${new URL(r.url()).pathname}`);
  });
  await drawer.getByRole('button', { name: /^Review/ }).click();

  // One collapsed diff per stream, with the number of changed lines.
  const review = page.getByRole('dialog', { name: 'Edit 2 streams' });
  await expect(review.locator('details.stream')).toHaveCount(2);
  const first = review.locator('details.stream', { hasText: 'be-a' });
  await expect(first).not.toHaveAttribute('open', '');
  await first.locator('summary').click();
  await expect(first.getByRole('group', { name: 'Changes of be-a' })).toContainText('"cbr_kbps": 6000');
  // be-a loses its own "no descrambling" (back to following the global setting); be-b has none.
  await expect(first.getByRole('group', { name: 'Changes of be-a' })).toContainText('"descramble"');
  const second = review.locator('details.stream', { hasText: 'be-b' });
  await second.locator('summary').click();
  await expect(second.getByRole('group', { name: 'Changes of be-b' })).toContainText('"cbr_kbps": 6000');
  await expect(second.getByRole('group', { name: 'Changes of be-b' })).not.toContainText('descramble');

  await review.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('2 streams changed.').first()).toBeVisible();
  expect(writes).toEqual(['POST /api/v1/bulk/streams']);
  await expect.poll(() => [fileStream('be-a')?.outputs[0].cbr_kbps, fileStream('be-b')?.outputs[0].cbr_kbps]).toEqual([6000, 6000]);
  expect(fileStream('be-a')?.inputs[0].descramble).toBeUndefined();
  // The page says what happened and links back to the list with the same two streams ticked.
  const done = page.locator('.done').filter({ hasText: '2 streams changed.' });
  await expect(done).toBeVisible();
  await done.getByRole('link', { name: /Back to the streams/ }).click();
  await expect(bar(page)).toContainText('2 streams selected');
  await expect(tick(page, 'Edit A')).toBeChecked();
});

test('bulk edit: "no descrambling" and a metadata text with a per-stream placeholder', async ({ page }) => {
  await login(page);
  await openEditor(page);
  const drawer = editor(page);

  await drawer.getByLabel('Descrambling', { exact: true }).selectOption('none');
  await drawer.getByLabel('Find a setting').fill('Description');
  await pick(drawer, 'Description', 'Set to');
  await drawer.getByLabel('Description value').fill('Channel {stream.id}, number {n}');
  await drawer.getByRole('button', { name: /^Review/ }).click();

  const review = page.getByRole('dialog', { name: 'Edit 2 streams' });
  await review.locator('details.stream', { hasText: 'be-b' }).locator('summary').click();
  await expect(review.getByRole('group', { name: 'Changes of be-b' })).toContainText('Channel be-b, number 1');
  await review.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('2 streams changed.').first()).toBeVisible();

  await expect.poll(() => fileStream('be-a')?.description).toBe('Channel be-a, number 0');
  expect(fileStream('be-b')?.description).toBe('Channel be-b, number 1');
  expect(fileStream('be-a')?.inputs[0].descramble).toEqual({ type: 'none' });
  expect(fileStream('be-b')?.inputs[0].descramble).toEqual({ type: 'none' });
});

test('bulk edit: an output that would clash is refused in the review', async ({ page }) => {
  await login(page);
  await openEditor(page);
  const drawer = editor(page);

  await pick(drawer, 'Add an output to every stream', 'Add');
  await drawer.getByLabel('Output id', { exact: true }).fill('mc');
  await drawer.getByLabel('Address', { exact: true }).fill('239.9.9.9');
  await drawer.getByLabel('Port', { exact: true }).fill('5000');
  // Without "its own port" both streams would send to the same destination.
  await drawer.getByLabel(/Each stream gets its own port/).uncheck();
  await drawer.getByRole('button', { name: /^Review/ }).click();

  const review = page.getByRole('dialog', { name: 'Edit 2 streams' });
  await expect(review.getByRole('alert')).toContainText('239.9.9.9:5000');
  await expect(review.getByRole('button', { name: /^Save/ })).toBeDisabled();
  await review.getByRole('button', { name: 'Back to editing' }).click();
  expect(fileStream('be-a')?.outputs.map((o) => o.id)).toEqual(['u']);
});

test('bulk edit: "Find a setting" narrows the fields, and a stream can be taken out of the selection', async ({ page }) => {
  await login(page);
  await openEditor(page);
  const drawer = editor(page);

  await drawer.getByLabel('Find a setting').fill('retention');
  await expect(drawer.getByRole('group', { name: 'Keep recordings', exact: true })).toBeVisible();
  await expect(drawer.getByRole('group', { name: 'Constant bit rate', exact: true })).toHaveCount(0);
  await drawer.getByLabel('Find a setting').fill('zzzz');
  await expect(drawer.getByText('No setting matches')).toBeVisible();
  await drawer.getByLabel('Find a setting').fill('');

  await page.getByRole('button', { name: 'Remove Edit B from the selection' }).click();
  await expect(page).toHaveURL(/#\/streams\/\+bulk\?ids=be-a$/);
  await expect(page.getByRole('region', { name: 'Selected streams' })).not.toContainText('Edit B');
  await expect(page.getByRole('region', { name: 'Selected streams' })).toContainText('1 stream');
});
