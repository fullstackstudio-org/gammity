// Named zz- so it runs last: it makes finished sessions, and the statistics test counts them.
// Bulk actions on lists, the Logs link in the header, the searchable EPG source with its "add as a
// new source" flow, and the readable validation problems in the review dialog. The streams are
// added through the API first and removed at the end, so the other tests keep their two streams.

import { expect, test, type APIRequestContext, type Page } from './test';
import { PORT } from './worker';
import { readFileSync } from 'node:fs';
import { CONFIG, openAdvanced } from './helpers';
import http from 'node:http';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const PASSWORD = 'e2e-password-1';
const port = PORT;

interface FileStream {
  id: string;
  enabled?: boolean;
  tags?: string[];
  epg?: { source: string; channel: string };
}
const fileConfig = () => JSON.parse(readFileSync(CONFIG, 'utf8')) as { streams: FileStream[]; epg?: { sources?: { id: string; url?: string }[] } };
const fileStream = (id: string) => fileConfig().streams.find((s) => s.id === id);

async function login(page: Page, user: string) {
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

const IDS = ['bulk-a', 'bulk-b', 'bulk-c'];

test.beforeAll(async ({ playwright, gammity }, testInfo) => {
  await gammity.forFile(testInfo.file);
  const { api, csrf, rev } = await admin(playwright);
  for (const id of IDS) {
    const reply = await api.post('/api/v1/streams', {
      data: {
        id,
        name: `Bulk ${id.slice(-1).toUpperCase()}`,
        inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true }],
        outputs: [{ type: 'http_ts', id: 'ts' }],
      },
      headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() },
    });
    expect(reply.ok(), await reply.text()).toBe(true);
  }
  await api.dispose();
});

test.afterAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  const left = fileConfig().streams.map((s) => s.id).filter((id) => IDS.includes(id));
  if (left.length > 0) {
    await api.post('/api/v1/bulk/streams', { data: { action: 'delete', ids: left }, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  }
  // The EPG source the tests added.
  const cfg = fileConfig();
  if (cfg.epg?.sources?.length) {
    const got = (await (await api.get('/api/v1/config')).json()) as { data: { config: Record<string, unknown> }; revision: string };
    const config = got.data.config as { epg?: { sources?: unknown[] } };
    delete config.epg;
    await api.put('/api/v1/config', { data: config, headers: { 'X-CSRF-Token': csrf, 'If-Match': got.revision } });
  }
  await api.dispose();
});

const rowOf = (page: Page, name: string) => page.getByRole('row').filter({ hasText: name });
const tick = (page: Page, name: string) => page.getByRole('checkbox', { name: `Select ${name}` });
const bar = (page: Page) => page.getByRole('region', { name: 'Actions for the selection' });

test('bulk disable: two streams, one review, one request', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await expect(rowOf(page, 'Bulk A')).toBeVisible();
  await tick(page, 'Bulk A').check();
  await tick(page, 'Bulk B').check();
  await expect(bar(page)).toContainText('2 streams selected');

  const writes: string[] = [];
  page.on('request', (r) => {
    if (r.method() !== 'GET' && !r.url().endsWith('/plan')) writes.push(`${r.method()} ${new URL(r.url()).pathname}`);
  });
  await bar(page).getByRole('button', { name: 'Disable', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('"enabled": false');
  // The impact: the two running channels stop.
  await expect(dialog.getByRole('button', { name: /^Save/ })).toBeEnabled();
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('2 streams turned off.')).toBeVisible();

  expect(writes).toEqual(['POST /api/v1/bulk/streams']);
  await expect.poll(() => [fileStream('bulk-a')?.enabled, fileStream('bulk-b')?.enabled, fileStream('bulk-c')?.enabled]).toEqual([false, false, undefined]);
  // The selection is gone after the change.
  await expect(bar(page)).toHaveCount(0);

  // And back on, so the next tests have running streams.
  await tick(page, 'Bulk A').check();
  await tick(page, 'Bulk B').check();
  await bar(page).getByRole('button', { name: 'Enable', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('2 streams turned on.')).toBeVisible();
  await expect.poll(() => fileStream('bulk-a')?.enabled).toBeUndefined();
});

test('shift-click ticks a range, select-all follows the filter and Escape clears', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  // Rows that just restarted would move to the top: keep the config order for the range.
  await page.getByLabel('Sort by').selectOption('config');
  await tick(page, 'Bulk A').click();
  await tick(page, 'Bulk C').click({ modifiers: ['Shift'] });
  await expect(bar(page)).toContainText('3 streams selected');
  await expect(tick(page, 'Bulk B')).toBeChecked();
  await page.keyboard.press('Escape');
  await expect(bar(page)).toHaveCount(0);

  // "Select all listed" takes what the search leaves.
  await page.getByPlaceholder(/Search name/).fill('bulk');
  await page.getByRole('checkbox', { name: 'Select all listed streams' }).check();
  await expect(bar(page)).toContainText('3 streams selected');
  await page.getByPlaceholder(/Search name/).fill('bulk-b');
  await page.getByRole('checkbox', { name: 'Select all listed streams' }).uncheck();
  await expect(bar(page)).toContainText('2 streams selected');
  await bar(page).getByRole('button', { name: 'Clear selection' }).click();
  await page.getByPlaceholder(/Search name/).fill('');
});

test('bulk tags are added in one change', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await tick(page, 'Bulk A').check();
  await tick(page, 'Bulk C').check();
  await bar(page).getByRole('button', { name: 'Tags…' }).click();
  const tags = page.getByRole('dialog', { name: /Tags of 2 streams/ });
  await tags.getByRole('combobox', { name: 'Tags' }).fill('sports');
  await page.keyboard.press('Enter');
  await expect(tags.getByRole('button', { name: 'Remove sports' })).toBeVisible();
  await tags.getByRole('button', { name: 'Review' }).click();
  const dialog = page.getByRole('dialog', { name: /Add tags to 2 streams/ });
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('sports');
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('Tags of 2 streams changed.')).toBeVisible();
  await expect.poll(() => [fileStream('bulk-a')?.tags, fileStream('bulk-b')?.tags, fileStream('bulk-c')?.tags]).toEqual([['sports'], undefined, ['sports']]);
});

test('bulk restart asks first and reports the result', async ({ page }) => {
  await login(page, 'operator');
  await page.goto('/#/streams');
  await tick(page, 'Bulk A').check();
  await tick(page, 'Bulk B').check();
  // An operator may restart but not edit the config.
  await expect(bar(page).getByRole('button', { name: 'Tags…' })).toBeDisabled();
  await expect(bar(page).getByRole('button', { name: 'Delete…' })).toBeDisabled();
  await bar(page).getByRole('button', { name: 'Restart', exact: true }).click();
  // The confirmation is always a dialog: the question as its title, the action as its button.
  const confirm = page.getByRole('dialog', { name: 'Restart 2 channels?' });
  await expect(confirm).toBeVisible();
  await expect(confirm.getByRole('button', { name: 'Cancel' })).toBeVisible();
  await confirm.locator('[data-confirm-action]').click();
  await expect(page.getByText('2 streams restarted.')).toBeVisible();
  await expect(page.getByRole('status').filter({ hasText: 'Restarting: 2 of 2 done' })).toBeVisible();
});

test('bulk sessions: disconnect what is ticked, filters decide what select-all means', async ({ page }) => {
  const viewers = [0, 1].map(
    () =>
      new Promise<http.ClientRequest>((resolveRequest) => {
        const request = http.get(`http://127.0.0.1:${port}/play/bulk-a`, (res) => {
          res.on('data', () => undefined);
          res.on('error', () => undefined);
          resolveRequest(request);
        });
        request.on('error', () => undefined);
      }),
  );
  const requests = await Promise.all(viewers);
  try {
    await login(page, 'operator');
    await page.goto('/#/sessions');
    const rows = page.locator('tbody tr.row').filter({ hasText: 'Bulk A' });
    await expect(rows).toHaveCount(2, { timeout: 20_000 });
    await page.getByRole('checkbox', { name: 'Select all listed sessions' }).check();
    await expect(bar(page)).toContainText('2 sessions selected');
    await bar(page).getByRole('button', { name: 'Close 2 sessions…' }).click();
    await page.getByRole('dialog', { name: 'Close 2 sessions?' }).getByRole('button', { name: 'Close 2 sessions' }).click();
    await expect(page.getByText('2 sessions closed.')).toBeVisible();
    await expect(rows).toHaveCount(0, { timeout: 20_000 });
  } finally {
    for (const r of requests) r.destroy();
  }
});

test('an observer sees no checkboxes', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/streams');
  await expect(rowOf(page, 'Bulk A')).toBeVisible();
  await expect(page.getByRole('checkbox', { name: /^Select/ })).toHaveCount(0);
  await page.goto('/#/sessions');
  await expect(page.getByRole('heading', { name: 'Sessions', exact: true })).toBeVisible();
  await expect(page.getByRole('checkbox', { name: /^Select/ })).toHaveCount(0);
});

test('Logs is in the rail and Config no longer lists it', async ({ page }) => {
  await login(page, 'admin');
  const header = page.getByRole('navigation', { name: 'Main menu' });
  await header.getByRole('link', { name: 'Logs', exact: true }).click();
  await expect(page).toHaveURL(/#\/logs$/);
  await expect(page.getByRole('heading', { name: 'Logs', exact: true })).toBeVisible();
  await expect(header.getByRole('link', { name: 'Logs', exact: true })).toHaveAttribute('aria-current', 'page');
  await page.goto('/#/settings/system');
  await expect(page.getByRole('navigation', { name: 'Settings sections' }).getByRole('link', { name: 'Logs' })).toHaveCount(0);
  // The old addresses still lead there.
  await page.goto('/#/settings/logs');
  await expect(page).toHaveURL(/#\/logs$/);
});

test('a URL typed into the EPG source becomes a new source, saved in the same change', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/bulk-b/settings');
  await openAdvanced(page);
  await page.getByRole('switch', { name: 'Add a programme guide to this stream' }).check();
  const source = page.getByRole('combobox', { name: 'EPG source' });
  // In view first: the list is placed beside the field when it opens.
  await source.evaluate((e) => e.scrollIntoView({ block: 'center' }));
  await source.click();
  // The list offers the way to add one.
  await expect(page.getByRole('option', { name: '+ New EPG source…' })).toBeVisible();
  await source.fill('http://epg.example.net/guides/npo-1.xml');
  await page.getByRole('option', { name: /Add .* as a new EPG source/ }).click();
  await expect(page.getByText(/New EPG source .*epg-example-net-npo-1.* is added when you save/)).toBeVisible();
  await page.getByRole('combobox', { name: 'Channel in that source', exact: true }).fill('npo1.nl');
  await page.keyboard.press('Escape');

  const writes: { method: string; path: string; body: Record<string, unknown> }[] = [];
  page.on('request', (r) => {
    if (r.method() === 'PUT') writes.push({ method: r.method(), path: new URL(r.url()).pathname, body: r.postDataJSON() as Record<string, unknown> });
  });
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toContainText('New EPG source epg-example-net-npo-1');
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('Stream bulk-b saved.')).toBeVisible();

  expect(writes).toHaveLength(1);
  expect(writes[0].path).toBe('/api/v1/streams/bulk-b');
  expect(writes[0].body.new_epg_sources).toEqual([{ id: 'epg-example-net-npo-1', url: 'http://epg.example.net/guides/npo-1.xml' }]);
  const cfg = fileConfig();
  expect(cfg.epg?.sources?.map((s) => s.id)).toEqual(['epg-example-net-npo-1']);
  expect(fileStream('bulk-b')?.epg).toEqual({ source: 'epg-example-net-npo-1', channel: 'npo1.nl' });

  // Now the source is one of the options, with its URL as the secondary text.
  await page.reload();
  await page.getByRole('combobox', { name: 'EPG source' }).click();
  await expect(page.getByRole('option', { name: /epg-example-net-npo-1.*xmltv · http:\/\/epg\.example\.net/ })).toBeVisible();
});


test('the searchable select works from the keyboard and follows the combobox pattern', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/bulk-a/settings');
  await openAdvanced(page);
  await page.getByRole('switch', { name: 'Add a programme guide to this stream' }).check();
  const source = page.getByRole('combobox', { name: 'EPG source' });
  await source.focus();
  // The list opens with the focus.
  await expect(source).toHaveAttribute('aria-expanded', 'true');
  await page.keyboard.press('Escape');
  await expect(source).toHaveAttribute('aria-expanded', 'false');
  await page.keyboard.press('ArrowDown');
  await expect(source).toHaveAttribute('aria-expanded', 'true');
  await expect(page.getByRole('listbox')).toBeVisible();
  // Typing filters on the id and on the secondary text (the URL).
  await page.keyboard.type('example');
  await expect(page.getByRole('listbox').getByRole('option')).toHaveCount(2);
  await expect(page.getByRole('listbox').getByRole('option').first()).toContainText('epg-example-net-npo-1');
  await expect(source).toHaveAttribute('aria-activedescendant', /-o0$/);
  await page.keyboard.press('Enter');
  await expect(page.getByRole('listbox')).toHaveCount(0);
  await expect(source).toHaveValue('epg-example-net-npo-1');
  // Escape closes without changing the value, and Tab moves on.
  await page.keyboard.press('ArrowDown');
  await expect(page.getByRole('option', { name: /epg-example-net-npo-1/ })).toHaveAttribute('aria-selected', 'true');
  await page.keyboard.press('Escape');
  await expect(page.getByRole('listbox')).toHaveCount(0);
  await expect(source).toHaveValue('epg-example-net-npo-1');
  await page.keyboard.press('Tab');
  await expect(source).not.toBeFocused();
});

test('a stream gets a new XMLTV source from a dialog on its Settings tab, saved in the same change', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/bulk-b/settings');
  await openAdvanced(page);
  const guide = page.getByRole('switch', { name: 'Add a programme guide to this stream' });
  await guide.uncheck();
  await guide.check();
  await page.getByRole('button', { name: 'New source', exact: true }).first().click();
  const dialog = page.getByRole('dialog', { name: 'New EPG source' });
  await dialog.getByLabel('XMLTV URL').fill('http://epg.example.net/dialog/guide.xml');
  // The name follows the address until it is typed over.
  await expect(dialog.getByLabel('Name of this source')).toHaveValue('epg-example-net-guide');
  await dialog.getByRole('button', { name: 'Create source' }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText(/New EPG source .*epg-example-net-guide.* is added when you save/)).toBeVisible();
  await expect(page.getByText('Channels appear after saving.')).toBeVisible();

  await page.getByRole('combobox', { name: 'Channel in that source', exact: true }).fill('guide1.nl');
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const review = page.getByRole('dialog');
  await expect(review).toContainText('New EPG source epg-example-net-guide');
  await review.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('Stream bulk-b saved.')).toBeVisible();
  expect(fileConfig().epg?.sources?.map((s) => s.id)).toContain('epg-example-net-guide');
  expect(fileStream('bulk-b')?.epg).toMatchObject({ source: 'epg-example-net-guide' });
});

test('a bad reference shows the plain message with a readable place, and Go to field focuses the field', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/bulk-c/settings');
  await openAdvanced(page);
  // The field turns a typed URL into a source id, so the bad reference is made on the wire: the
  // plan and the write of this stream carry the URL itself as `epg.source`, with no new source.
  const url = 'http://zenders.example.net/epg/npo1.xml';
  await page.getByRole('switch', { name: 'Add a programme guide to this stream' }).check();
  const source = page.getByRole('combobox', { name: 'EPG source' });
  await source.evaluate((e) => e.scrollIntoView({ block: 'center' }));
  await source.click();
  await source.fill(url);
  await page.getByRole('option', { name: /Add .* as a new EPG source/ }).click();
  await page.getByRole('combobox', { name: 'Channel in that source', exact: true }).fill('npo1');
  await page.keyboard.press('Escape');
  await page.route('**/api/v1/streams/bulk-c/plan*', async (route) => {
    const body = route.request().postDataJSON() as { epg?: { source?: string }; new_epg_sources?: unknown };
    delete body.new_epg_sources;
    body.epg = { ...(body.epg ?? {}), source: url };
    await route.continue({ postData: JSON.stringify(body) });
  });
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  const problem = dialog.getByRole('alert');
  await expect(problem).toContainText('Stream Bulk C (id bulk-c) → Settings → Source');
  await expect(problem).toContainText('epg.source takes the id of an EPG source, not a URL.');
  await expect(problem).toContainText('Add "http://zenders.example.net/epg/npo1.xml" under Settings → EPG sources and use its id here.');
  // The raw path stays as small text.
  await expect(problem).toContainText('streams[');
  await expect(dialog.getByRole('button', { name: /^Save/ })).toBeDisabled();

  await problem.getByRole('button', { name: 'Go to field' }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page).toHaveURL(/#\/streams\/bulk-c\/settings$/);
  await expect(page.getByRole('combobox', { name: 'EPG source' })).toBeFocused();
});

test('bulk delete removes the streams in one reviewed change', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByPlaceholder(/Search name/).fill('bulk');
  await page.getByRole('checkbox', { name: 'Select all listed streams' }).check();
  await expect(bar(page)).toContainText('3 streams selected');
  await bar(page).getByRole('button', { name: 'Delete…' }).click();
  const dialog = page.getByRole('dialog', { name: 'Delete 3 streams' });
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('Bulk A');
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('3 streams deleted.')).toBeVisible();
  await expect.poll(() => fileConfig().streams.filter((s) => IDS.includes(s.id)).length).toBe(0);
});
