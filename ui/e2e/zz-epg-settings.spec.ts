// Named zz- so it runs after the other specs: it seeds `epg` through the API and removes it again
// at the end, so the specs that expect no EPG source (settings.spec.ts) are not disturbed.
// Settings, EPG: a table of guide sources (where each guide comes from, its status, what it is
// published as), one page per source with its export under it, and an export that two sources share.
// With GAMMITY_E2E_SHOTS=<dir> it also writes screenshots of the table with 48 sources.

import { expect, test, type APIRequestContext, type Page } from './test';
import { PORT } from './worker';
import { mkdirSync } from 'node:fs';
import { configInFile, login, reviewAndSave, streamsInFile } from './helpers';

const PASSWORD = 'e2e-password-1';
const port = PORT;
const SHOTS = process.env.GAMMITY_E2E_SHOTS;

type Epg = { sources?: Record<string, unknown>[]; exports?: Record<string, unknown>[] };

async function admin(playwright: { request: { newContext: (o: { baseURL: string }) => Promise<APIRequestContext> } }) {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const reply = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await reply.json()) as { data: { csrf_token: string } }).data.csrf_token;
  return { api, csrf };
}

/** Replaces `epg` in the config through the API. */
async function setEpg(playwright: Parameters<typeof admin>[0], epg: Epg | undefined) {
  const { api, csrf } = await admin(playwright);
  const read = (await (await api.get('/api/v1/config')).json()) as { revision: string; data?: { status?: { revision: string } } };
  const revision = read.revision ?? read.data?.status?.revision;
  const full = configInFile();
  if (epg) full.epg = epg;
  else delete full.epg;
  const reply = await api.put('/api/v1/config', { data: full, headers: { 'X-CSRF-Token': csrf, 'If-Match': revision } });
  expect(reply.ok(), await reply.text()).toBe(true);
  await api.dispose();
}

const seeded: Epg = {
  sources: [
    { id: 'demo-guide', type: 'eit', stream: 'demo', services: [1] },
    { id: 'second-guide', type: 'eit', stream: 'second' },
    { id: 'nl-xmltv', url: 'http://127.0.0.1:9/nl.xml' },
  ],
  exports: [{ id: 'demo-guide', sources: ['demo-guide'], file: '/tmp/gammity-e2e-demo.xml', channel_id: 'a07j' }],
};

test.beforeAll(async ({ playwright, gammity }, testInfo) => {
  await gammity.forFile(testInfo.file);
  await setEpg(playwright, seeded);
});
test.afterAll(async ({ playwright }) => {
  await setEpg(playwright, undefined);
});

const table = (page: Page) => page.locator('[data-epg-table]');
const row = (page: Page, id: string) => table(page).locator(`tr[data-source="${id}"]`);
const epgInFile = () => (configInFile().epg ?? {}) as Epg;

test('the table says where each guide comes from and what it is published as', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/epg');
  await expect(page.getByText(/^3 guide sources · 1 published · \d errors?$/)).toBeVisible();
  const demo = row(page, 'demo-guide');
  await expect(demo).toContainText('EIT');
  // stream-detail.spec.ts renames the demo stream earlier in the run: read its current name.
  const demoName = (streamsInFile().find((s) => s.id === 'demo') as unknown as { name: string }).name;
  await expect(demo).toContainText(`From the broadcast of stream ${demoName}, service 1`);
  await expect(demo.getByRole('link', { name: demoName, exact: true }).nth(1)).toHaveAttribute('href', /#\/streams\/demo$/);
  await expect(demo).toContainText('gammity-e2e-demo.xml');
  await expect(demo).toContainText('a07j');
  await expect(row(page, 'second-guide')).toContainText('Not published');
  await expect(row(page, 'nl-xmltv')).toContainText('From an XMLTV URL 127.0.0.1:9/nl.xml');
  // No export is called a source: the old list of exports is gone.
  await expect(page.getByRole('heading', { name: 'Exports' })).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'Guide sources', exact: true })).toBeVisible();

  // Search, then sort.
  await page.getByRole('searchbox', { name: 'Search guide sources' }).fill('a07j');
  await expect(table(page).locator('tbody tr')).toHaveCount(1);
  await page.getByRole('searchbox', { name: 'Search guide sources' }).fill('');
  await expect(table(page).locator('tbody tr')).toHaveCount(3);
  await page.getByRole('button', { name: /^Guide source/ }).click();
  await expect(table(page).locator('tbody tr').first()).toHaveAttribute('data-source', /demo-guide|second-guide/);
});

test('a row opens the page of the source, with the export right under it', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/epg');
  await row(page, 'demo-guide').click();
  await expect(page).toHaveURL(/#\/settings\/epg\/sources\/demo-guide$/);
  await expect(page.getByRole('navigation', { name: 'Breadcrumb' })).toContainText('EPG');
  const from = page.getByRole('heading', { name: 'Where the guide comes from' });
  const to = page.getByRole('heading', { name: 'Where it is published' });
  await expect(from).toBeVisible();
  await expect(to).toBeVisible();
  const [a, b] = [await from.boundingBox(), await to.boundingBox()];
  expect(a!.y).toBeLessThan(b!.y);
  await expect(page.getByLabel('XMLTV file', { exact: true })).toHaveValue('/tmp/gammity-e2e-demo.xml');
  await expect(page.getByLabel('Channel id', { exact: true })).toHaveValue('a07j');
  await page.getByRole('navigation', { name: 'Breadcrumb' }).getByRole('link', { name: 'EPG' }).click();
  await expect(page).toHaveURL(/#\/settings\/epg$/);
});

test('an export added under a source is written to epg.exports, and removed again', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/epg/sources/second-guide');
  await expect(page.getByText('Not published.')).toBeVisible();
  await page.getByRole('button', { name: 'Publish this guide' }).click();
  await page.getByLabel('XMLTV file', { exact: true }).fill('/tmp/gammity-e2e-second.xml');
  await page.getByLabel('Channel id', { exact: true }).fill('{service_name}');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/)).toBeVisible();
  const made = epgInFile().exports?.find((e) => e.id === 'second-guide');
  expect(made).toMatchObject({ id: 'second-guide', sources: ['second-guide'], file: '/tmp/gammity-e2e-second.xml', channel_id: '{service_name}', http: true });

  await page.goto('/#/settings/epg');
  await expect(row(page, 'second-guide')).toContainText('gammity-e2e-second.xml');
  await row(page, 'second-guide').click();
  await page.getByRole('button', { name: 'Remove export' }).click();
  await page.getByRole('dialog').locator('[data-confirm-action]').click();
  await reviewAndSave(page);
  await expect.poll(() => epgInFile().exports?.some((e) => e.id === 'second-guide')).toBe(false);
});

test('an export that publishes two sources shows under both and is editable from either', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/epg/sources/second-guide');
  await page.getByLabel('Add this guide to an existing published file').selectOption('demo-guide');
  await expect(page.getByText('This export also uses source')).toBeVisible();
  await expect(page.getByRole('link', { name: 'demo-guide', exact: true })).toBeVisible();
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/)).toBeVisible();
  await expect.poll(() => epgInFile().exports?.find((e) => e.id === 'demo-guide')?.sources).toEqual(['demo-guide', 'second-guide']);

  // From the other source it is the same export, and an edit there changes it for both.
  await page.goto('/#/settings/epg/sources/demo-guide');
  await expect(page.getByText('This export also uses source')).toBeVisible();
  await page.getByLabel('Channel id', { exact: true }).fill('b08k');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/)).toBeVisible();
  await expect.poll(() => epgInFile().exports?.find((e) => e.id === 'demo-guide')?.channel_id).toBe('b08k');
  await page.goto('/#/settings/epg');
  await expect(row(page, 'second-guide')).toContainText('b08k');
  await expect(row(page, 'demo-guide')).toContainText('b08k');
});

test('a new guide source is added on a page of its own and saved', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/epg');
  await page.getByRole('link', { name: 'Add guide source' }).click();
  await expect(page).toHaveURL(/#\/settings\/epg\/sources\/\+new$/);
  await page.getByLabel('Name of this guide source').fill('fresh');
  await page.getByLabel('Type').selectOption('xmltv');
  await page.getByLabel('XMLTV URL').fill('http://127.0.0.1:9/fresh.xml');
  await reviewAndSave(page);
  await expect(page).toHaveURL(/#\/settings\/epg\/sources\/fresh$/);
  expect(epgInFile().sources?.find((s) => s.id === 'fresh')).toMatchObject({ id: 'fresh', url: 'http://127.0.0.1:9/fresh.xml' });
  expect(epgInFile().exports?.some((e) => (e.sources as string[] | undefined)?.includes('fresh')) ?? false).toBe(false);
});

test('removing a source takes the files that only publish it along', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/epg/sources/fresh');
  await page.getByRole('button', { name: 'Remove guide source' }).click();
  await page.getByRole('dialog').locator('[data-confirm-action]').click();
  await confirmReview(page);
  await expect(page).toHaveURL(/#\/settings\/epg$/);
  await expect.poll(() => epgInFile().sources?.some((s) => s.id === 'fresh')).toBe(false);
});

async function confirmReview(page: Page) {
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: /^Save/ }).click();
}

test('screenshots of the table with 48 sources and of a source page', async ({ page, playwright }) => {
  test.skip(!SHOTS, 'set GAMMITY_E2E_SHOTS=<dir> to write them');
  mkdirSync(SHOTS!, { recursive: true });
  const sources = Array.from({ length: 48 }, (_, i) => {
    const code = `a${String(i + 1).padStart(2, '0')}${'jkmn'[i % 4]}`;
    return { id: code, type: 'eit', stream: i % 2 ? 'demo' : 'second', services: [26000 + i * 10] };
  });
  const exports = sources.map((s) => ({ id: s.id, sources: [s.id], file: `/var/www/epg/${s.id === 'a01j' ? 'tvoranje' : s.id}.xml`, channel_id: s.id }));
  await setEpg(playwright, { sources, exports });
  await login(page, 'admin');
  // Some sources are failing or still loading in the picture.
  await page.route('**/api/v1/epg/sources', async (route) => {
    const stamp = new Date(Date.now() - 120_000).toISOString();
    const body = sources.map((s, i) => ({
      id: s.id, kind: 'eit', location: `stream ${s.stream}`, state: i % 17 === 5 ? 'error' : 'ok', refreshing: false, loads: 4, channels: 1, events: 170 + i,
      last_success: stamp, last_error: i % 17 === 5 ? 'no EIT sections seen for 10 minutes' : null, last_error_at: i % 17 === 5 ? stamp : null, warnings: [],
      eit: { services: 1, schedule_complete: 1, sections: 5, dropped_sections: 0, invalid_sections: 0, services_with_schedule: 1, stored_events: 180 },
    }));
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data: body, revision: 'r2' }) });
  });
  for (const [name, width, height] of [['1440', 1440, 1000], ['390', 390, 900]] as const) {
    await page.setViewportSize({ width, height });
    await page.goto('/#/settings/epg');
    await expect(page.getByText('48 guide sources')).toBeVisible();
    await page.waitForTimeout(400);
    await page.screenshot({ path: `${SHOTS}/epg-table-${name}.png` });
    await page.goto('/#/settings/epg/sources/a01j');
    await expect(page.getByRole('heading', { name: 'Where it is published' })).toBeVisible();
    await page.waitForTimeout(400);
    await page.screenshot({ path: `${SHOTS}/epg-source-${name}.png`, fullPage: true });
  }
  await setEpg(playwright, seeded);
});
