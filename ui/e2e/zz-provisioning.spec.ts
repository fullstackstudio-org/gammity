// Named zz- so it runs after the other specs: it starts a mock hook (a plain HTTP server in this
// process) that lists three channels, adds it as a provisioning source from the Provisioning
// page, applies two of the three and finds the new streams in the Streams list with the badge
// "from <source>". Everything it makes is removed again at the end.
//
// GAMMITY_E2E_SHOTS=<dir> also saves screenshots of the page there (for review, not asserted).

import { expect, test, type APIRequestContext } from './test';
import { PORT } from './worker';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { configInFile, login } from './helpers';

const PASSWORD = 'e2e-password-1';
const port = PORT;
const shots = process.env.GAMMITY_E2E_SHOTS;
const SOURCE = 'prov';
const TEMPLATE = 'prov-tpl';

const CHANNELS = [
  { key: 'news-hd', name: 'Example News', category: 'News' },
  { key: 'sport-hd', name: 'Example Sport', category: 'Sport' },
  { key: 'movies-hd', name: 'Example Movies', category: 'Movies' },
].map((c) => ({ ...c, inputs: [{ type: 'hls', id: 'main', url: `https://origin.example.net/${c.key}/index.m3u8` }] }));

let hook: Server;
let hookUrl = '';
/** How many times gammity asked the mock hook. */
let asked = 0;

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

test.beforeAll(async ({ playwright, gammity }, testInfo) => {
  await gammity.forFile(testInfo.file);
  hook = createServer((req, res) => {
    req.resume();
    req.on('end', () => {
      asked += 1;
      res.setHeader('Content-Type', 'application/json');
      res.end(JSON.stringify({ etag: 'v1', complete: true, channels: CHANNELS }));
    });
  });
  await new Promise<void>((done) => hook.listen(0, '127.0.0.1', done));
  hookUrl = `http://127.0.0.1:${(hook.address() as AddressInfo).port}/discover`;

  // The template: a stream that stays turned off.
  const { api, csrf, rev } = await admin(playwright);
  const reply = await api.post('/api/v1/streams', {
    data: { id: TEMPLATE, name: 'Provisioning template', enabled: false, inputs: [], outputs: [{ type: 'http_ts', id: 'ts' }] },
    headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() },
  });
  expect(reply.ok(), await reply.text()).toBe(true);
  await api.dispose();
});

test.afterAll(async ({ playwright }) => {
  await new Promise<void>((done) => hook.close(() => done()));
  const { api, csrf, rev } = await admin(playwright);
  const full = configInFile();
  delete full.provisioning;
  const endpoints = ((full.hooks ?? {}) as { endpoints?: { id: string }[] }).endpoints ?? [];
  const rest = endpoints.filter((e) => e.id !== `${SOURCE}-channels`);
  if (rest.length > 0) full.hooks = { ...full.hooks, endpoints: rest };
  else delete full.hooks;
  full.streams = (full.streams ?? []).filter((s: { id: string; provisioned?: unknown }) => s.id !== TEMPLATE && !s.provisioned);
  const reply = await api.put('/api/v1/config', { data: full, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(reply.ok(), await reply.text()).toBe(true);
  await api.dispose();
});

test('a source is added against a mocked hook, two of three new channels are applied and carry the badge', async ({ page, playwright }) => {
  await page.setViewportSize({ width: 1360, height: 1000 });
  await login(page, 'admin');

  // The page is a tab of the Streams section.
  await page.goto('/#/streams');
  await page.getByRole('navigation', { name: 'Streams sections' }).getByRole('link', { name: 'Provisioning', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Provisioning' }).first()).toBeVisible();
  await expect(page.getByText('No source yet.')).toBeVisible();

  // Three questions; the rest is under More options.
  await page.getByRole('button', { name: 'Add source' }).first().click();
  const dialog = page.getByRole('dialog', { name: 'Add a source' });
  await dialog.getByLabel('Hook address').fill(hookUrl);
  await expect(dialog.getByLabel('Template stream')).toHaveValue(TEMPLATE);
  await expect(dialog.getByLabel('New and changed channels')).toHaveValue('review');
  if (shots) {
    await page.waitForTimeout(500);
    await page.screenshot({ path: `${shots}/r2-12-add-source.png` });
  }
  await dialog.getByText('More options').click();
  await dialog.getByLabel('Name of the source').fill(SOURCE);
  if (shots) {
    await page.waitForTimeout(500);
    await page.screenshot({ path: `${shots}/r2-12-add-source-more.png` });
  }
  await dialog.getByRole('button', { name: 'Add source' }).click();
  const card = page.locator(`[data-source="${SOURCE}"]`);
  await expect(page.getByText(`Source ${SOURCE} added.`)).toBeVisible();

  // The hosts of provisioned inputs are screened when the answer is fetched: a name that does not
  // resolve (origin.example.net is made up) is skipped unless the hook's allowed_hosts lists it.
  // The dialog has no field for that, so it is set on the hook endpoint the dialog wrote, and the
  // source runs again.
  const { api, csrf, rev } = await admin(playwright);
  const full = configInFile();
  const endpoint = full.hooks.endpoints.find((e: { id: string }) => e.id === `${SOURCE}-channels`);
  endpoint.allowed_hosts = ['origin.example.net'];
  const put = await api.put('/api/v1/config', { data: full, headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() } });
  expect(put.ok(), await put.text()).toBe(true);
  await api.dispose();
  // The only source on the page; its Run now sits in the head of its section, next to the card.
  await page.getByRole('button', { name: 'Run now' }).click();

  // The hook answers three new channels.
  const group = card.getByRole('region', { name: 'New' });
  await expect(group.getByRole('listitem')).toHaveCount(3);
  await expect(page.getByText('Working', { exact: true })).toBeVisible();
  await expect(page.getByText(/^Last run just now: 3 channels\./)).toBeVisible();
  expect(asked).toBeGreaterThanOrEqual(1);
  await expect(group.getByText('prov-news-hd')).toBeVisible();

  // The file has the hook, the template and the source, saved in one write.
  const saved = configInFile();
  expect(saved.hooks.endpoints.find((e: { id: string }) => e.id === `${SOURCE}-channels`)).toMatchObject({ type: 'source_discover', url: hookUrl });
  // The signing secret was made in the background.
  const secret = saved.hooks.endpoints.find((e: { id: string }) => e.id === `${SOURCE}-channels`).secret;
  expect(typeof secret === "string" && secret.length >= 16 && secret !== "***").toBe(true);
  expect(saved.provisioning.sources[0]).toMatchObject({ id: SOURCE, type: 'discover', hook: `${SOURCE}-channels`, template: TEMPLATE, apply: 'review' });

  // Tick two, apply: the plan is shown first.
  await group.getByRole('checkbox', { name: 'Select news-hd' }).click();
  await group.getByRole('checkbox', { name: 'Select sport-hd' }).click();
  const bar = page.getByRole('region', { name: 'Actions for the selection' });
  await expect(bar).toContainText('2 channels selected');
  if (shots) {
    // Let the toasts go, so the page shows alone.
    await page.waitForTimeout(7000);
    await page.screenshot({ path: `${shots}/r2-12-proposal.png` });
  }
  await bar.getByRole('button', { name: 'Apply', exact: true }).click();
  const review = page.getByRole('dialog', { name: `Apply to ${SOURCE}` });
  await expect(review.getByText('Applies 2 new in one save.')).toBeVisible();
  await expect(review.getByLabel('Impact of this change')).toBeVisible();
  await review.getByRole('button', { name: 'Apply 2 changes' }).click();
  await expect(review).toBeHidden();

  // The third channel is still proposed; the other two are streams now.
  await expect(group.getByRole('listitem')).toHaveCount(1);
  await expect(group.getByText('prov-movies-hd')).toBeVisible();
  const streams = configInFile().streams as { id: string; name?: string; provisioned?: { source: string; key: string }; enabled?: boolean; category?: string }[];
  const made = streams.filter((s) => s.provisioned?.source === SOURCE).map((s) => s.id).sort();
  expect(made).toEqual(['prov-news-hd', 'prov-sport-hd']);
  expect(streams.find((s) => s.id === 'prov-news-hd')).toMatchObject({ name: 'Example News', category: 'News', provisioned: { source: SOURCE, key: 'news-hd' } });
  expect(streams.find((s) => s.id === TEMPLATE)?.enabled).toBe(false);

  // In the Streams list both carry the badge; the stream page shows it too.
  await page.goto('/#/streams');
  await expect(page.getByText(`from ${SOURCE}`, { exact: true })).toHaveCount(2);
  await expect(page.getByRole('link', { name: 'Example News' }).first()).toBeVisible();
  if (shots) {
    await page.waitForTimeout(7000);
    await page.screenshot({ path: `${shots}/r2-12-streams-badge.png` });
  }
  await page.goto('/#/streams/prov-news-hd');
  await expect(page.getByRole('link', { name: `from ${SOURCE}` })).toHaveAttribute('href', '#/provisioning');
});

test('ignoring a channel takes it off the proposal and it can be proposed again', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/provisioning');
  const card = page.locator(`[data-source="${SOURCE}"]`);
  const group = card.getByRole('region', { name: 'New' });
  await expect(group.getByRole('listitem')).toHaveCount(1);
  await group.getByRole('checkbox', { name: 'Select movies-hd' }).click();
  await page.getByRole('region', { name: 'Actions for the selection' }).getByRole('button', { name: 'Ignore' }).click();
  await expect(card.getByText('Nothing to do')).toBeVisible();
  expect(configInFile().provisioning.sources[0].ignore).toEqual(['movies-hd']);
  await card.getByRole('button', { name: 'Stop ignoring movies-hd' }).click();
  await expect(group.getByRole('listitem')).toHaveCount(1);
  expect(configInFile().provisioning.sources[0].ignore).toBeUndefined();
});
