// Named zz- so it runs after the other specs: it adds its own streams and library files through the
// API and removes them at the end, so the other tests keep their streams.
// The media library: the Media page (upload, the page of a file with rename, used by and delete), the picker in the fallback
// control of a stream, and the bulk "Set fallback" with its review.

import { expect, test, type APIRequestContext, type Page } from './test';
import { PORT } from './worker';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CONFIG, RUN_DIR } from './helpers';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const FIXTURES = join(root, 'tests', 'fixtures');
const SHOTS = process.env.GAMMITY_SHOTS ?? join(RUN_DIR, 'shots');
const PASSWORD = 'e2e-password-1';
const port = PORT;

interface Input {
  id: string;
  type: string;
  path?: string;
  text?: string;
  loop?: boolean;
}
const streamInputs = (id: string): Input[] =>
  ((JSON.parse(readFileSync(CONFIG, 'utf8')) as { streams: { id: string; inputs: Input[] }[] }).streams.find((s) => s.id === id)?.inputs) ?? [];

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

const main = () => ({ type: 'file', id: 'main', path: join(FIXTURES, 'h264_aac_spts.ts'), loop: true });

test.beforeAll(async ({ playwright, gammity }, testInfo) => {
  await gammity.forFile(testInfo.file);
  mkdirSync(SHOTS, { recursive: true });
  const { api, csrf, rev } = await admin(playwright);
  for (const id of ['mf-a', 'mf-b']) {
    const data = { id, name: `Media ${id.slice(-1).toUpperCase()}`, enabled: false, inputs: [main()], outputs: [{ type: 'http_ts', id: 'ts' }] };
    const reply = await api.post('/api/v1/streams', { data, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
    expect(reply.ok(), await reply.text()).toBe(true);
  }
  await api.dispose();
});

test.afterAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  // Streams first: a file that a stream uses cannot be deleted.
  await api.post('/api/v1/bulk/streams', { data: { action: 'delete', ids: ['mf-a', 'mf-b', 'mf-img', 'mf-bulk'] }, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  const list = (await (await api.get('/api/v1/media')).json()) as { data: { items: { id: string }[] } };
  for (const m of list.data.items) await api.delete(`/api/v1/media/${m.id}`, { headers: { 'X-CSRF-Token': csrf } });
  await api.dispose();
});

const png = join(FIXTURES, 'media_slate.png');
const clip = join(FIXTURES, 'h264_aac_spts.ts');
const card = (page: Page, name: string) => page.getByRole('listitem').filter({ hasText: name });

// A tile is a link to the page of the file.
const open = (page: Page, name: string) => card(page, name).getByRole('link', { name: `Open ${name}` });

test('the Media page: upload by the drop zone, a refused file, rename in the panel, and the library after a reload', async ({ page }) => {
  await login(page);
  await page.goto('/#/media');
  await expect(page.getByRole('heading', { name: 'Media', exact: true })).toBeVisible();
  await expect(page.getByText('The library is empty.')).toBeVisible();

  await page.getByLabel('Files to upload').setInputFiles([png, clip, join(root, 'README.md')]);
  // The README is refused before it is sent; the other two are stored.
  await expect(card(page, 'media_slate.png')).toBeVisible();
  await expect(card(page, 'h264_aac_spts.ts')).toBeVisible();
  await expect(page.getByRole('alert')).toContainText('README.md');
  await expect(card(page, 'media_slate.png')).toContainText('PNG · 64×36');
  await expect(card(page, 'media_slate.png')).toContainText('Not used');
  // The internal file name is not on the tile.
  await expect(card(page, 'media_slate.png')).not.toContainText(/m[0-9a-f]{12}/);
  await expect(card(page, 'h264_aac_spts.ts')).toContainText('TS');
  // The thumbnails come from the server.
  await expect(card(page, 'media_slate.png').locator('img')).toBeVisible();
  await page.screenshot({ path: join(SHOTS, 'media-page.png'), fullPage: true });

  // Search, filter and sort.
  await page.getByRole('searchbox', { name: 'Search files' }).fill('slate');
  await expect(card(page, 'h264_aac_spts.ts')).toHaveCount(0);
  await page.getByRole('searchbox', { name: 'Search files' }).fill('');
  await page.getByRole('group', { name: 'Show' }).getByRole('button', { name: 'Videos' }).click();
  await expect(card(page, 'media_slate.png')).toHaveCount(0);
  await expect(card(page, 'h264_aac_spts.ts')).toBeVisible();
  await page.getByRole('group', { name: 'Show' }).getByRole('button', { name: 'All' }).click();
  await page.getByLabel('Sort by').selectOption('name');
  await expect(page.getByRole('list', { name: 'Media files' }).getByRole('listitem').first()).toContainText('h264_aac_spts.ts');

  // The tile opens the page of the file; the name is edited there.
  await open(page, 'media_slate.png').click();
  await expect(page).toHaveURL(/#\/media\/m[0-9a-f]{12}$/);
  await expect(page.getByText('Path on this server')).toBeVisible();
  await expect(page.getByTestId('media-path')).toHaveText(/\/media\/m[0-9a-f]{12}\.png$/);
  await expect(page.getByText('64 × 36')).toBeVisible();
  await expect(page.getByText('Nothing uses this file yet')).toBeVisible();
  await expect(page.getByTestId('no-variants')).toBeVisible();
  await page.waitForTimeout(450);
  await page.screenshot({ path: join(SHOTS, 'media-item.png'), fullPage: true });
  await page.getByRole('button', { name: 'Rename' }).click();
  const dialog = page.getByRole('dialog', { name: 'Rename file' });
  await dialog.getByRole('textbox', { name: 'Name' }).fill('No signal');
  await dialog.getByRole('button', { name: 'Save name' }).click();
  await expect(page.getByRole('heading', { name: /No signal/ })).toBeVisible();
  await page.getByRole('link', { name: 'Media', exact: true }).click();
  await expect(card(page, 'No signal')).toBeVisible();
  await page.reload();
  await expect(card(page, 'No signal')).toBeVisible();
});

test('the fallback control picks a picture from the library and saves its path', async ({ page }) => {
  await login(page);
  await page.goto('/#/streams/mf-a/inputs');
  const fb = page.locator('section.fb');
  await fb.getByRole('radio', { name: /^Show a picture/ }).click();
  await fb.getByRole('button', { name: 'Choose a picture' }).click();
  const dialog = page.getByRole('dialog', { name: 'Choose a picture' });
  await expect(dialog.getByRole('button', { name: 'Use No signal' })).toBeVisible();
  // Only pictures are offered for a picture fallback.
  await expect(dialog.getByText('h264_aac_spts.ts')).toHaveCount(0);
  // The dialogs fade in; the picture is taken when they have settled.
  await page.waitForTimeout(450);
  await page.screenshot({ path: join(SHOTS, 'media-picker.png') });
  await dialog.getByRole('button', { name: 'Use No signal' }).click();
  await expect(dialog).toBeHidden();
  await expect(fb).toContainText('No signal');

  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => streamInputs('mf-a').at(-1)?.type).toBe('image');
  const path = streamInputs('mf-a').at(-1)?.path ?? '';
  expect(path).toMatch(/\/media\/m[0-9a-f]{12}\.png$/);

  // The library now says who uses the picture.
  await page.goto('/#/media');
  await expect(card(page, 'No signal')).toContainText('Used by 1 stream');
});

test('upload inside the picker uses the new file at once', async ({ page }) => {
  await login(page);
  await page.goto('/#/streams/mf-b/inputs');
  const fb = page.locator('section.fb');
  await fb.getByRole('radio', { name: /^Play a video/ }).click();
  await fb.getByRole('button', { name: 'Choose a video' }).click();
  const dialog = page.getByRole('dialog', { name: 'Choose a video' });
  await expect(dialog.getByText('h264_aac_spts.ts')).toBeVisible();
  // A picture is not a video: refused before it is sent, and the dialog stays open.
  await dialog.getByLabel('Files to upload').setInputFiles([png]);
  await expect(dialog.getByRole('alert')).toContainText('needs a video');
  await dialog.getByRole('button', { name: 'Use h264_aac_spts.ts' }).click();
  await expect(fb).toContainText('h264_aac_spts.ts');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => streamInputs('mf-b').at(-1)?.type).toBe('file');
});

test('bulk "Set fallback": review per stream, save, and remove again', async ({ page, playwright }) => {
  // mf-a has a video fallback, mf-b none; both get the picture. (The picture fallback the previous
  // test gave mf-a is swapped for a video first, so the picture is a change for it too.)
  {
    const { api, csrf, rev } = await admin(playwright);
    const got = (await (await api.get('/api/v1/streams/mf-a')).json()) as { data: { inputs: Input[] } & Record<string, unknown> };
    const data = { ...got.data, inputs: [got.data.inputs[0], { ...got.data.inputs[1], type: 'file', path: join(FIXTURES, 'h264_aac_spts.ts') }] };
    const put = await api.put('/api/v1/streams/mf-a', { data, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
    expect(put.ok(), await put.text()).toBe(true);
    await api.dispose();
  }
  await login(page);
  await page.goto('/#/streams/+bulk?ids=mf-a,mf-b');
  await page.getByRole('region', { name: 'Common changes' }).getByRole('button', { name: 'Set fallback' }).click();
  const form = page.getByRole('dialog', { name: 'Set the fallback' });
  await expect(form.getByRole('button', { name: 'Review' })).toBeDisabled();
  await form.getByRole('button', { name: 'Use No signal' }).click();
  await expect(form).toContainText('Chosen: No signal');
  // The dialogs fade in; the picture is taken when they have settled.
  await page.waitForTimeout(450);
  await page.screenshot({ path: join(SHOTS, 'media-bulk-form.png') });

  const writes: string[] = [];
  page.on('request', (r) => {
    if (r.method() !== 'GET' && !r.url().endsWith('/plan')) writes.push(`${r.method()} ${new URL(r.url()).pathname}`);
  });
  await form.getByRole('button', { name: 'Review' }).click();
  const review = page.getByRole('dialog', { name: 'Set the fallback: 2 streams' });
  await expect(review.locator('details.stream')).toHaveCount(2);
  await review.locator('details.stream', { hasText: 'mf-b' }).locator('summary').click();
  await expect(review.getByRole('group', { name: 'Changes of mf-b' })).toContainText('"type": "image"');
  // The dialogs fade in; the picture is taken when they have settled.
  await page.waitForTimeout(450);
  await page.screenshot({ path: join(SHOTS, 'media-bulk-review.png') });
  expect(writes).toEqual([]);
  expect(streamInputs('mf-b').at(-1)?.type).toBe('file');

  await review.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('2 streams changed.').first()).toBeVisible();
  expect(writes).toEqual(['POST /api/v1/bulk/streams']);
  await expect.poll(() => streamInputs('mf-b').at(-1)?.type).toBe('image');
  expect(streamInputs('mf-a').at(-1)?.type).toBe('image');
  expect(streamInputs('mf-b')).toHaveLength(2);

  // Remove the fallback of both.
  await page.getByRole('region', { name: 'Common changes' }).getByRole('button', { name: 'Set fallback' }).click();
  const none = page.getByRole('dialog', { name: 'Set the fallback' });
  await none.getByLabel('Fallback', { exact: true }).selectOption('none');
  await none.getByRole('button', { name: 'Review' }).click();
  await page.getByRole('dialog', { name: 'Set the fallback: 2 streams' }).getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => streamInputs('mf-a').length).toBe(1);
  expect(streamInputs('mf-b')).toHaveLength(1);
});

test('a file in use cannot be deleted: the panel says by which streams; an unused one goes after a confirmation', async ({ page, playwright }) => {
  await login(page);
  await page.goto('/#/streams/mf-a/inputs');
  const fb = page.locator('section.fb');
  await fb.getByRole('radio', { name: /^Show a picture/ }).click();
  await fb.getByRole('button', { name: 'Choose a picture' }).click();
  await page.getByRole('dialog', { name: 'Choose a picture' }).getByRole('button', { name: 'Use No signal' }).click();
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => streamInputs('mf-a').length).toBe(2);

  await page.goto('/#/media');
  await expect(card(page, 'No signal')).toContainText('Used by 1 stream');
  await open(page, 'No signal').click();
  await expect(page.getByTestId('media-used-by').getByRole('link', { name: /mf-a/ })).toHaveAttribute('href', '#/streams/mf-a/inputs');
  await expect(page.getByText('Used by 1 stream: remove it there first')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Delete', exact: true })).toBeDisabled();
  await page.waitForTimeout(450);
  await page.screenshot({ path: join(SHOTS, 'media-delete-in-use.png') });

  // The server refuses as well, with or without force.
  const { api, csrf } = await admin(playwright);
  const list = (await (await api.get('/api/v1/media')).json()) as { data: { items: { id: string; name: string }[] } };
  const id = list.data.items.find((m) => m.name === 'No signal')?.id ?? '';
  for (const q of ['', '?force=true']) {
    const refused = await api.delete(`/api/v1/media/${id}${q}`, { headers: { 'X-CSRF-Token': csrf } });
    expect(refused.status()).toBe(409);
    expect(((await refused.json()) as { error: { message: string } }).error.message).toContain("stream 'mf-a'");
  }
  await api.dispose();

  // Take the fallback away again (bulk "None"); the file is free and goes.
  await page.goto('/#/streams/+bulk?ids=mf-a');
  await page.getByRole('region', { name: 'Common changes' }).getByRole('button', { name: 'Set fallback' }).click();
  const none = page.getByRole('dialog', { name: 'Set the fallback' });
  await none.getByLabel('Fallback', { exact: true }).selectOption('none');
  await none.getByRole('button', { name: 'Review' }).click();
  await page.getByRole('dialog', { name: /^Set the fallback:/ }).getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => streamInputs('mf-a').length).toBe(1);

  await page.goto('/#/media');
  await expect(card(page, 'No signal')).toContainText('Not used');
  await page.getByRole('group', { name: 'Show' }).getByRole('button', { name: 'Unused' }).click();
  await expect(card(page, 'No signal')).toBeVisible();
  await open(page, 'No signal').click();
  await page.getByRole('button', { name: 'Delete', exact: true }).click();
  await page.getByRole('dialog', { name: 'Delete No signal?' }).getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(page).toHaveURL(/#\/media$/);
  await expect(card(page, 'No signal')).toHaveCount(0);

  // Download from the page of the file.
  await open(page, 'h264_aac_spts.ts').click();
  const [download] = await Promise.all([page.waitForEvent('download'), page.getByRole('button', { name: 'Download', exact: true }).click()]);
  expect(download.suggestedFilename()).toBe('h264_aac_spts.ts');

  await page.getByRole('button', { name: 'Delete', exact: true }).click();
  await page.getByRole('dialog', { name: 'Delete h264_aac_spts.ts?' }).getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(page.getByText('The library is empty.')).toBeVisible();
});

test('an observer sees the library but cannot change it', async ({ page, playwright }) => {
  const { api, csrf } = await admin(playwright);
  const up = await api.post('/api/v1/media', { headers: { 'X-CSRF-Token': csrf }, multipart: { file: { name: 'obs.png', mimeType: 'image/png', buffer: readFileSync(png) } } });
  expect(up.ok(), await up.text()).toBe(true);
  await api.dispose();
  await login(page, 'observer');
  await page.goto('/#/media');
  await expect(card(page, 'obs.png')).toBeVisible();
  await expect(page.getByLabel('Files to upload')).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Upload', exact: true })).toHaveCount(0);
  await open(page, 'obs.png').click();
  await expect(page.getByText('Path on this server')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Download', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Delete', exact: true })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Rename' })).toHaveCount(0);
  await expect(page.getByTestId('variant-form')).toHaveCount(0);
});

test('an image input shows its library name and its picture is changed again from the input drawer', async ({ page, playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  const upload = async (name: string) => {
    const up = await api.post('/api/v1/media', { headers: { 'X-CSRF-Token': csrf }, multipart: { file: { name, mimeType: 'image/png', buffer: readFileSync(png) } } });
    expect(up.ok(), await up.text()).toBe(true);
    return ((await up.json()) as { data: { uploaded: { path: string }[] } }).data.uploaded[0].path;
  };
  const first = await upload('pick-first.png');
  const second = await upload('pick-second.png');
  const data = { id: 'mf-img', name: 'Media image', enabled: false, inputs: [{ type: 'image', id: 'slate', path: first }], outputs: [{ type: 'http_ts', id: 'ts' }] };
  const made = await api.post('/api/v1/streams', { data, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(made.ok(), await made.text()).toBe(true);
  await api.dispose();

  await login(page);
  await page.goto('/#/streams/mf-img/inputs');
  // The row says the display name, not the internal path.
  const row = page.locator('li.irow').filter({ hasText: 'pick-first.png' }).first();
  await expect(row).toBeVisible();
  await expect(page.getByText(first)).toHaveCount(0);
  await row.getByText('pick-first.png').click();

  const drawer = page.locator('[data-item="inputs:0"]');
  const field = drawer.locator('[data-setting="path"]');
  await expect(field.getByTestId('media-name')).toHaveText('pick-first.png');
  await expect(field).toContainText('PNG · 64×36');
  // The raw path stays reachable, but only under More options.
  await drawer.getByRole('button', { name: /More options/ }).click();
  await expect(drawer.locator('[data-setting="path-raw"] input')).toHaveValue(first);
  await expect(drawer.locator('[data-setting="path-raw"] input')).toBeVisible();

  await field.getByRole('button', { name: 'Change' }).click();
  const dialog = page.getByRole('dialog', { name: 'Choose a picture' });
  // Pictures only.
  await expect(dialog.getByText('h264_aac_spts.ts')).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Use pick-second.png' }).click();
  await expect(dialog).toBeHidden();
  await expect(field.getByTestId('media-name')).toHaveText('pick-second.png');
  await page.getByRole('button', { name: 'Done' }).click();
  // The row follows the draft before it is saved.
  await expect(page.locator('li.irow')).toContainText('pick-second.png');

  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => streamInputs('mf-img')[0]?.path).toBe(second);
  expect(streamInputs('mf-img')[0]).not.toHaveProperty('url');
});

test('bulk actions on the Media page: tick tiles, a file in use is skipped with its reason, the rest is deleted; the tile menu deletes one', async ({ page, playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  const upload = async (name: string) => {
    const up = await api.post('/api/v1/media', { headers: { 'X-CSRF-Token': csrf }, multipart: { file: { name, mimeType: 'image/png', buffer: readFileSync(png) } } });
    expect(up.ok(), await up.text()).toBe(true);
    return ((await up.json()) as { data: { uploaded: { path: string }[] } }).data.uploaded[0].path;
  };
  await upload('bulk-free-1.png');
  await upload('bulk-free-2.png');
  const used = await upload('bulk-used.png');
  await upload('bulk-menu.png');
  const data = { id: 'mf-bulk', name: 'Media bulk', enabled: false, inputs: [{ type: 'image', id: 'slate', path: used }], outputs: [{ type: 'http_ts', id: 'ts' }] };
  const made = await api.post('/api/v1/streams', { data, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(made.ok(), await made.text()).toBe(true);
  await api.dispose();

  await login(page);
  await page.goto('/#/media');
  await page.getByRole('searchbox', { name: 'Search files' }).fill('bulk-');
  const bar = page.getByRole('region', { name: 'Actions for the selection' });
  await expect(bar).toHaveCount(0);

  // Tick two tiles, then Escape clears the selection.
  await card(page, 'bulk-free-1.png').getByRole('checkbox').check();
  await card(page, 'bulk-used.png').getByRole('checkbox').check();
  await expect(bar).toContainText('2 files selected');
  await page.keyboard.press('Escape');
  await expect(bar).toHaveCount(0);

  await card(page, 'bulk-free-1.png').getByRole('checkbox').check();
  await card(page, 'bulk-free-2.png').getByRole('checkbox').check();
  await card(page, 'bulk-used.png').getByRole('checkbox').check();
  await expect(bar).toContainText('3 files selected');

  // The confirm lists what goes and says what is skipped, and why.
  await bar.getByRole('button', { name: 'Delete…' }).click();
  const dialog = page.getByRole('dialog', { name: 'Delete 3 files?' });
  await expect(dialog).toContainText('bulk-free-1.png');
  await expect(dialog).toContainText('bulk-free-2.png');
  await expect(dialog).toContainText('1 in use, skipped: bulk-used.png (stream mf-bulk)');
  await expect(dialog).toContainText('also removes its variants');
  await dialog.getByRole('button', { name: 'Delete 2', exact: true }).click();
  await expect(page.getByText('2 files deleted, 1 in use, skipped.')).toBeVisible();
  await expect(card(page, 'bulk-free-1.png')).toHaveCount(0);
  await expect(card(page, 'bulk-free-2.png')).toHaveCount(0);
  await expect(card(page, 'bulk-used.png')).toBeVisible();

  // The "..." menu of one tile: Open, Download, Delete. A file in use only gets the reason.
  await card(page, 'bulk-used.png').getByRole('button', { name: 'More for bulk-used.png' }).click();
  await page.getByRole('menuitem', { name: 'Delete…' }).click();
  const refused = page.getByRole('dialog', { name: 'Delete bulk-used.png?' });
  await expect(refused).toContainText('1 in use, skipped: bulk-used.png (stream mf-bulk)');
  await expect(refused.getByRole('button', { name: /^Delete/ })).toHaveCount(0);
  await refused.getByRole('button', { name: 'Close', exact: true }).first().click();

  await card(page, 'bulk-menu.png').getByRole('button', { name: 'More for bulk-menu.png' }).click();
  const [download] = await Promise.all([page.waitForEvent('download'), page.getByRole('menuitem', { name: 'Download' }).click()]);
  expect(download.suggestedFilename()).toBe('bulk-menu.png');
  await card(page, 'bulk-menu.png').getByRole('button', { name: 'More for bulk-menu.png' }).click();
  await page.getByRole('menuitem', { name: 'Delete…' }).click();
  await page.getByRole('dialog', { name: 'Delete bulk-menu.png?' }).getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(card(page, 'bulk-menu.png')).toHaveCount(0);
});

// ---- playing a video, the browser preview, replacing a file --------------------------------------

const mpeg2 = join(FIXTURES, 'mpeg2_mp2_spts.ts');

/** Uploads a file through the API; returns its id. */
async function put(api: APIRequestContext, csrf: string, file: string, name: string, mimeType = 'video/mp2t'): Promise<string> {
  const up = await api.post('/api/v1/media', { headers: { 'X-CSRF-Token': csrf }, multipart: { file: { name, mimeType, buffer: readFileSync(file) } } });
  expect(up.ok(), await up.text()).toBe(true);
  return ((await up.json()) as { data: { uploaded: { id: string }[] } }).data.uploaded[0].id;
}

/** Whether this browser decodes H.264 through Media Source (Playwright's Chromium does not ship it; Chrome does). */
const h264 = (page: Page) => page.evaluate(() => !!(window as { MediaSource?: { isTypeSupported(t: string): boolean } }).MediaSource?.isTypeSupported('video/mp4; codecs="avc1.4d401f"'));

test('a video with a codec the browser decodes plays on its page; one it cannot decode says so', async ({ page, playwright }) => {
  const { api, csrf } = await admin(playwright);
  const good = await put(api, csrf, clip, 'play-h264.ts');
  const bad = await put(api, csrf, mpeg2, 'play-mpeg2.ts');
  await login(page);

  await page.goto(`/#/media/${good}`);
  const player = page.getByTestId('media-player');
  await expect(player).toBeVisible();
  if (await h264(page)) {
    const requests: { range: string | undefined; status: number }[] = [];
    page.on('response', (r) => {
      if (r.url().includes(`/media/${good}/play`)) requests.push({ range: r.request().headers()['range'], status: r.status() });
    });
    await expect(player).toHaveAttribute('data-verdict', 'ok');
    await player.getByRole('button', { name: 'Play play-h264.ts' }).click();
    const video = player.locator('video');
    await expect(video).toBeVisible();
    await expect.poll(() => video.evaluate((v: HTMLVideoElement) => v.currentTime), { timeout: 15_000 }).toBeGreaterThan(0.3);
    expect(requests.length).toBeGreaterThan(0);
    await page.screenshot({ path: join(SHOTS, 'media-play.png') });
  } else {
    // A browser without H.264: the same note as for any codec it cannot decode.
    await expect(player).toHaveAttribute('data-verdict', 'blocked');
    await expect(page.getByTestId('media-play-note')).toContainText('H.264 video');
  }

  await page.goto(`/#/media/${bad}`);
  await expect(player).toHaveAttribute('data-verdict', 'blocked');
  await expect(page.getByTestId('media-play-note')).toContainText('MPEG-2 video');
  // Nothing to play, only the way out.
  await expect(player.getByRole('button', { name: /^Play / })).toHaveCount(0);
  await expect(player.getByRole('button', { name: 'Make a browser preview' })).toBeVisible();
  await page.screenshot({ path: join(SHOTS, 'media-play-blocked.png') });

  for (const id of [good, bad]) await api.delete(`/api/v1/media/${id}`, { headers: { 'X-CSRF-Token': csrf } });
  await api.dispose();
});

test('"Make a browser preview" makes an H.264 + AAC variant that plays instead of the original', async ({ page, playwright }) => {
  const { api, csrf } = await admin(playwright);
  const listed = (await (await api.get('/api/v1/media')).json()) as { data: { ffmpeg: boolean } };
  test.skip(!listed.data.ffmpeg, 'the server has no ffmpeg');
  const id = await put(api, csrf, mpeg2, 'preview-mpeg2.ts');
  await login(page);
  await page.goto(`/#/media/${id}`);
  const player = page.getByTestId('media-player');
  await expect(player).toHaveAttribute('data-verdict', 'blocked');
  await player.getByRole('button', { name: 'Make a browser preview' }).click();

  // The variant is made in the background: it is listed under Variants and ready after a while.
  await expect
    .poll(
      async () => {
        const d = (await (await api.get(`/api/v1/media/${id}`)).json()) as { data: { variant_items: { status: string; video_codec?: string; audio_codec?: string }[] } };
        const v = d.data.variant_items[0];
        return v ? `${v.status} ${v.video_codec ?? ''} ${v.audio_codec ?? ''}`.trim() : 'none';
      },
      { timeout: 60_000 },
    )
    .toBe('ready h264 aac');

  if (await h264(page)) {
    await expect(page.getByTestId('media-play-variant')).toBeVisible({ timeout: 15_000 });
    await player.getByRole('button', { name: /^Play / }).click();
    const video = player.locator('video');
    await expect.poll(() => video.evaluate((v: HTMLVideoElement) => v.currentTime), { timeout: 15_000 }).toBeGreaterThan(0.3);
    await page.screenshot({ path: join(SHOTS, 'media-play-preview.png') });
  }

  // The original is untouched, and deleting it takes the preview along.
  const del = await api.delete(`/api/v1/media/${id}`, { headers: { 'X-CSRF-Token': csrf } });
  expect(del.ok(), await del.text()).toBe(true);
  await api.dispose();
});

test('the server sends a video in byte ranges, and only to people who are signed in', async ({ playwright }) => {
  const { api, csrf } = await admin(playwright);
  const id = await put(api, csrf, clip, 'range.ts');
  const whole = readFileSync(clip);
  const part = await api.get(`/api/v1/media/${id}/play`, { headers: { Range: 'bytes=188-375' } });
  expect(part.status()).toBe(206);
  expect(part.headers()['content-range']).toBe(`bytes 188-375/${whole.length}`);
  expect(Buffer.compare(await part.body(), whole.subarray(188, 376))).toBe(0);
  expect((await api.get(`/api/v1/media/${id}/play`, { headers: { Range: `bytes=${whole.length + 5}-` } })).status()).toBe(416);
  expect((await api.get('/api/v1/media/m000000000000/play')).status()).toBe(404);
  const stranger = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  expect((await stranger.get(`/api/v1/media/${id}/play`)).status()).toBe(401);
  await stranger.dispose();
  await api.delete(`/api/v1/media/${id}`, { headers: { 'X-CSRF-Token': csrf } });
  await api.dispose();
});

test('Replace file swaps the content under the same name; it is off while the file has variants', async ({ page, playwright }) => {
  const { api, csrf } = await admin(playwright);
  const id = await put(api, csrf, png, 'swap.png', 'image/png');
  const before = readFileSync(png);
  // A valid PNG with a few extra bytes after the end: another file with the same picture.
  const other = join(here, '.run', 'swap-other.png');
  writeFileSync(other, Buffer.concat([before, Buffer.from('gammity-replaced')]));
  await login(page);
  await page.goto(`/#/media/${id}`);

  await page.getByLabel('Replacement file').setInputFiles(other);
  const dialog = page.getByRole('dialog', { name: 'Replace file' });
  await expect(dialog).toContainText('swap.png');
  await expect(dialog).toContainText('swap-other.png');
  await dialog.getByRole('button', { name: 'Replace', exact: true }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText('swap.png replaced.')).toBeVisible();
  const d = (await (await api.get(`/api/v1/media/${id}`)).json()) as { data: { id: string; name: string; size_bytes: number } };
  expect(d.data.name).toBe('swap.png');
  expect(d.data.size_bytes).toBe(before.length + 'gammity-replaced'.length);

  // A different kind of file is refused, with the reason in the dialog.
  await page.getByLabel('Replacement file').setInputFiles(clip);
  await dialog.getByRole('button', { name: 'Replace', exact: true }).click();
  await expect(dialog.getByTestId('replace-error')).toContainText('stored as PNG');
  await dialog.getByRole('button', { name: 'Cancel' }).click();

  const listed = (await (await api.get('/api/v1/media')).json()) as { data: { ffmpeg: boolean } };
  if (listed.data.ffmpeg) {
    const made = await api.post(`/api/v1/media/${id}/variants`, { headers: { 'X-CSRF-Token': csrf }, data: { recipe: { kind: 'picture', format: 'jpeg' } } });
    expect(made.ok(), await made.text()).toBe(true);
    await page.reload();
    await expect(page.getByRole('button', { name: 'Replace file' })).toBeDisabled();
    await expect(page.getByText(/Delete its variant first/)).toBeVisible();
    await page.screenshot({ path: join(SHOTS, 'media-replace-blocked.png') });
  }
  await api.delete(`/api/v1/media/${id}`, { headers: { 'X-CSRF-Token': csrf } });
  await api.dispose();
});
