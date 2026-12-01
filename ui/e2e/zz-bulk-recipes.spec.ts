// Named zz- so it runs after the other specs: the streams are added through the API first and
// removed at the end, so the other tests keep their two streams.
// "Common changes" on the bulk editor page: one click, a small form, the same review, one save.

import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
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
  outputs: { id: string; type: string; mode?: string; interval_s?: number; address?: string; port?: number }[];
}
const fileStream = (id: string) => (JSON.parse(readFileSync(CONFIG, 'utf8')) as { streams: FileStream[] }).streams.find((s) => s.id === id);

async function login(page: Page, user = 'admin') {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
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

const IDS = ['rc-a', 'rc-b', 'rc-c', 'rc-d', 'rc-e'];
const input = () => ({ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true });

test.beforeAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  // rc-d has a preview output already; the others have none.
  const streams = IDS.map((id, i) => ({
    id,
    name: `Recipe ${id.slice(-1).toUpperCase()}`,
    inputs: [input()],
    outputs: id === 'rc-d' ? [{ type: 'preview', id: 'pic', mode: 'on_demand' }] : [{ type: 'udp', id: 'u', address: '127.0.0.1', port: 39500 + i }],
  }));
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
const recipes = (page: Page) => page.getByRole('region', { name: 'Common changes' });

test('turn previews on for three streams: three additions in the review, one save, a way back with the same selection', async ({ page }) => {
  await login(page);
  await page.goto('/#/streams');
  for (const n of ['A', 'B', 'C']) await tick(page, `Recipe ${n}`).check();
  await bar(page).getByRole('link', { name: 'Edit 3 streams…' }).click();
  await expect(page).toHaveURL(/#\/streams\/\+bulk\?ids=rc-a,rc-b,rc-c$/);

  await recipes(page).getByRole('button', { name: 'Turn previews on' }).click();
  const form = page.getByRole('dialog', { name: 'Turn previews on' });
  await expect(form).toContainText('For 3 streams');
  await form.getByLabel('Seconds between pictures (s)').fill('7');

  const writes: string[] = [];
  page.on('request', (r) => {
    if (r.method() !== 'GET' && !r.url().endsWith('/plan')) writes.push(`${r.method()} ${new URL(r.url()).pathname}`);
  });
  await form.getByRole('button', { name: 'Review' }).click();

  // The review: one collapsed diff per stream, each adding the preview output. Nothing is written yet.
  const review = page.getByRole('dialog', { name: 'Turn previews on: 3 streams' });
  await expect(review.locator('details.stream')).toHaveCount(3);
  await review.locator('details.stream', { hasText: 'rc-a' }).locator('summary').click();
  await expect(review.getByRole('group', { name: 'Changes of rc-a' })).toContainText('"type": "preview"');
  expect(writes).toEqual([]);
  expect(fileStream('rc-a')?.outputs.some((o) => o.type === 'preview')).toBe(false);

  await review.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('3 streams changed.').first()).toBeVisible();
  expect(writes).toEqual(['POST /api/v1/bulk/streams']);
  await expect
    .poll(() => ['rc-a', 'rc-b', 'rc-c'].map((id) => fileStream(id)?.outputs.find((o) => o.type === 'preview')?.interval_s))
    .toEqual([7, 7, 7]);

  // Back to the list: the same three are still ticked.
  await page.getByRole('link', { name: /Back to the streams/ }).click();
  await expect(bar(page)).toContainText('3 streams selected');
  await expect(tick(page, 'Recipe C')).toBeChecked();
});

test('turn previews on: a stream that has one is left out and said so', async ({ page }) => {
  await login(page);
  await page.goto('/#/streams/+bulk?ids=rc-d,rc-e');
  await recipes(page).getByRole('button', { name: 'Turn previews on' }).click();
  const form = page.getByRole('dialog', { name: 'Turn previews on' });
  await expect(form).toContainText('1 left out');
  await form.getByRole('button', { name: 'Review' }).click();

  const review = page.getByRole('dialog', { name: 'Turn previews on: 1 stream' });
  await expect(review.locator('details.stream')).toHaveCount(1);
  await expect(review.getByText('1 stream left out')).toBeVisible();
  await expect(review.getByText('it has a preview output already')).toBeVisible();
  await review.getByRole('button', { name: 'Back to editing' }).click();
  expect(fileStream('rc-e')?.outputs.some((o) => o.type === 'preview')).toBe(false);
});

test('UDP recipe: each stream gets its own destination and a clash is visible before the review', async ({ page }) => {
  await login(page);
  await page.goto('/#/streams/+bulk?ids=rc-a,rc-b');
  await recipes(page).getByRole('button', { name: 'Add a UDP multicast output' }).click();
  const form = page.getByRole('dialog', { name: 'Add a UDP multicast output' });
  await form.getByLabel('Address', { exact: true }).fill('239.77.0.1');
  await form.getByLabel('Port', { exact: true }).fill('6000');
  await expect(form.getByLabel('Destinations')).toContainText('239.77.0.1:6000');
  await expect(form.getByLabel('Destinations')).toContainText('239.77.0.1:6001');
  await expect(form.getByLabel('Destinations')).toContainText('No clashes');
  await expect(form.getByRole('button', { name: 'Review' })).toBeEnabled();

  // The same destination for every stream clashes with the first one.
  await form.getByLabel('What counts up per stream').selectOption('none');
  await expect(form.getByRole('alert')).toContainText('239.77.0.1:6000');
  await expect(form.getByRole('button', { name: 'Review' })).toBeDisabled();
});

test('add streams with the search of the list', async ({ page }) => {
  await login(page);
  await page.goto('/#/streams/+bulk?ids=rc-a');
  const list = page.getByRole('region', { name: 'Selected streams' });
  await expect(list).toContainText('1 stream');
  await list.getByRole('button', { name: 'Add streams' }).click();
  const add = page.getByRole('dialog', { name: 'Add streams' });
  await add.getByLabel('Search streams').fill('rc-b');
  await add.getByRole('checkbox', { name: 'Add Recipe B' }).check();
  await add.getByRole('button', { name: 'Add 1 stream' }).click();
  await expect(list).toContainText('2 streams');
  await expect(page).toHaveURL(/ids=rc-a,rc-b$/);

});

test('an observer gets a read-only page', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/streams/+bulk?ids=rc-a');
  await expect(page.getByRole('note').filter({ hasText: 'can look at the configuration but not change it' })).toBeVisible();
  await expect(page.getByRole('region', { name: 'Common changes' })).toHaveCount(0);
});
