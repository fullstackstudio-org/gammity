// The gammity link on the Nodes pages (the old Link screen is gone), against the real dashboard
// server with the link state mocked: the server under test has no link peers, so the config, the
// `link` and `nodes` WebSocket topics and the test endpoints are answered here (see `mockLink`).
// What is checked is what the dashboard does with them: every write goes through the review dialog
// with the revision it was opened at, a key is made for it and never leaves the browser except in the
// saved entry, a refused upstream shows its reason, pulls show their bit rate, derived parts are
// marked, and the mirror lag shows. The entries are written in the older spelling (`link.peers`,
// `link.upstreams`): the pages edit them where they are.
import { expect, test, type Page } from '@playwright/test';
import { login } from './helpers';
import { envelope, linkConfig, mockLink, origin, overview, now, type Obj } from './link-mock';

const dialog = (page: Page, name: string | RegExp) => page.getByRole('dialog', { name });
const bar = (page: Page) => page.getByRole('region', { name: 'Unsaved changes' });

test('a downstream: a new key is made for it, reviewed without the key, saved with the revision of the review, handed over once', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/nodes/edge-1');
  await expect(page.getByRole('heading', { name: 'Connection' })).toBeVisible();
  await page.getByRole('button', { name: 'Generate new key' }).click();
  await expect(bar(page)).toContainText('1 unsaved change');
  await bar(page).getByRole('button', { name: 'Save', exact: true }).click();

  // The review shows the entry with the key as a word, the plan of the server, and nothing is written yet.
  const review = dialog(page, 'Save edge-1');
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('(new key)');
  await expect(review).not.toContainText(/[0-9a-f]{64}/);
  await expect(review).toContainText('No stream restarts.');
  expect(mock.puts).toHaveLength(0);
  await review.getByRole('button', { name: /^Save/ }).click();

  expect(mock.puts).toHaveLength(1);
  expect(mock.puts[0].ifMatch).toBe('rev-1');
  const peers = mock.puts[0].body.link?.peers as Obj[];
  const key = String(peers[0].key);
  expect(key).toMatch(/^[0-9a-f]{64}$/);
  expect(peers).toEqual([{ id: 'edge-1', key }]);

  // The hand-over for the other server: the key once and the entry to paste there.
  const handover = dialog(page, 'Give this to the other server');
  await expect(handover).toBeVisible();
  await expect(handover.getByRole('textbox', { name: 'Key', exact: true })).toHaveValue(key);
  await expect(handover.getByRole('textbox', { name: 'Your peer id' })).toHaveValue('edge-1');
  await expect(handover.getByLabel('Entry for the other server')).toContainText('"peer": "edge-1"');
  await handover.getByRole('button', { name: 'I have copied it' }).click();
  await expect(handover).toBeHidden();

  // The key went into the saved entry (and the plan of that same change) and nowhere else.
  const where = mock.sent(key).filter((s) => !s.startsWith('PUT /api/v1/config') && !s.startsWith('POST /api/v1/config/plan'));
  expect(where, `the key was sent to ${where.join(', ')}`).toEqual([]);
});

test('an upstream: the connection is tested and saved through the review; a wrong address and a conflict are told in words', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/nodes/hq');
  await page.getByLabel('Address of the other server').fill('https://hq2.example.com:8443');
  await page.getByRole('button', { name: 'Test connection' }).click();
  await expect(page.locator('[data-test-result]')).toContainText('Works: Connected to gammity 0.4.0');
  expect(mock.tests).toHaveLength(1);
  expect(mock.tests[0].path).toBe('/api/v1/nodes/test');
  await bar(page).getByRole('button', { name: 'Save', exact: true }).click();
  const review = dialog(page, 'Save hq');
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"url": "https://hq2.example.com:8443"');
  await review.getByRole('button', { name: /^Save/ }).click();
  expect(mock.puts).toHaveLength(1);
  expect(mock.puts[0].ifMatch).toBe('rev-1');
  const upstreams = mock.puts[0].body.link?.upstreams as Obj[];
  expect(upstreams.find((u) => u.id === 'hq')).toMatchObject({ url: 'https://hq2.example.com:8443', peer: 'edge-1', key: '***' });
  // The other entries are written back as they were.
  expect(upstreams.map((u) => u.id)).toEqual(['hq', 'dr']);

  // A plain http address is refused in words, before anything is saved.
  await page.goto('/#/nodes/dr');
  await page.getByLabel('Address of the other server').fill('http://dr.example.com');
  await bar(page).getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByText('A plain http:// address needs "Allow plain HTTP" in the advanced settings.').first()).toBeVisible();
  await page.getByLabel('Address of the other server').fill('https://dr2.example.com');

  // Another writer saves first: the write is refused with a conflict and the change is reviewed again.
  await page.route('**/api/v1/config', async (route) => {
    if (route.request().method() !== 'PUT') return route.fallback();
    mock.revision = 'rev-other';
    return route.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'revision_conflict', message: 'changed' }, revision: 'rev-other' }) });
  });
  const puts = mock.puts.length;
  await bar(page).getByRole('button', { name: 'Save', exact: true }).click();
  await dialog(page, 'Save dr').getByRole('button', { name: /^Save/ }).click();
  await expect(dialog(page, 'Save dr')).toBeVisible();
  expect(mock.puts).toHaveLength(puts);
});

test('a refused upstream shows why on the list and its page, an update replaces the state (last wins)', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/nodes');
  const list = page.getByRole('list', { name: 'Nodes' });
  const dr = list.locator('li[data-node="dr"]');
  await expect(dr).toContainText('Key refused');
  await expect(dr).toContainText('the other server refused the key: unknown peer or wrong key');
  await expect(page.getByRole('list', { name: 'Warnings' })).toContainText('dr: clock differs by -31.0 s');
  const hq = list.locator('li[data-node="hq"]');
  await expect(hq).toContainText('Connected');
  await expect(hq).toContainText('gammity 0.4.0');
  await expect(list.locator('li[data-node="edge-1"]')).toContainText('Pulling 1 channel');
  // The link id of this server, and the refusals since the start.
  await expect(page.getByText('Link id of this server')).toContainText('origin');
  await page.getByText('Refused requests since the start').click();
  await expect(page.locator('details.refusals')).toContainText('bad_signature');

  // The page of the upstream: why, and the note about the clocks.
  await page.goto('/#/nodes/dr');
  const header = page.locator('[data-node-page="dr"]');
  await expect(header).toContainText('Key refused');
  await expect(page.locator('[data-section="live"]').first()).toContainText('The clocks differ by 31 s');

  // Two updates arrive within a second: only the newest state counts.
  const second = overview();
  (second.upstreams as Obj[])[1] = { ...(second.upstreams as Obj[])[1], state: 'up', error: null, hint: null, share: ['ts'] };
  mock.push(overview());
  mock.push(second);
  await expect(header).toContainText('Connected', { timeout: 15_000 });
  await expect(page.locator('[data-section="live"]').first()).not.toContainText('The clocks differ');
});

test('a downstream shows its pulls with a bit rate, and ending a pull asks first', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/nodes/edge-1');
  const pull = page.locator('[data-pull="7"]');
  await expect(pull).toContainText('demo');
  await expect(pull).toContainText('HTTP');
  // The bit rate needs two counters a measurable time apart.
  const counted = (bytes: number) => ({ ...overview(), sessions: [{ id: 7, peer: 'edge-1', stream: 'demo', transport: 'http', address: '192.0.2.7', bytes, since_ms: now - 90_000 }] });
  mock.push(counted(6_000_000));
  await page.waitForTimeout(3500);
  mock.push(counted(7_000_000));
  await expect(pull.locator('[data-rate]')).toContainText(/\d bit\/s|kbit\/s|Mbit\/s/, { timeout: 15_000 });
  await expect(pull.locator('[data-rate]')).not.toContainText('Gbit/s');

  // Ending a pull asks first and calls the server.
  let closed = false;
  await page.route('**/api/v1/link/sessions/7', (route) => {
    closed = true;
    return route.fulfill(envelope({ closed: true }));
  });
  await pull.getByRole('button', { name: 'Disconnect' }).click();
  await pull.locator('[data-confirm-action]').click();
  await expect.poll(() => closed).toBe(true);
});

test('removing a downstream names the pulls that end; the mirror rules of an upstream are on its page with what they derive', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/nodes/edge-1');
  await page.getByRole('button', { name: 'Remove', exact: true }).click();
  await page.locator('[data-confirm-action]').click();
  const review = dialog(page, 'Remove downstream edge-1');
  await expect(review).toContainText('1 running pull ends when this is saved.');
  await review.getByRole('button', { name: /^Remove/ }).click();
  await expect.poll(() => mock.puts.length).toBe(1);
  expect(mock.puts[0].body.link?.peers).toBeUndefined();
  expect(mock.puts[0].body.link?.upstreams).toHaveLength(2);

  await page.goto('/#/nodes/hq');
  const rule = page.locator('[data-mirror="all-hq"]');
  await expect(rule).toContainText('hq');
  await expect(rule).toContainText('12');
});

test('the mirror lag of an archive over the link shows with its state', async ({ page }) => {
  await mockLink(page, { link: linkConfig() }).then((mock) => {
    mock.streams.second = { dvr: { retention_h: 1, segment_s: 1, sync: { mode: 'mirror' } } };
  });
  await login(page, 'admin');
  await page.goto('/#/nodes/hq');
  const row = page.locator('[data-archive="second"]');
  await expect(row).toBeVisible();
  await expect(row).toContainText('Copy');
  await expect(row).toContainText('Catching up');
  await expect(row.locator('[data-lag]')).toContainText('12 min 34 s');
  await expect(row.locator('[data-lag]')).toContainText('50.0 MB to copy');
});

test('a stream with a gammity input: the stream is picked from the catalogue of its upstream, and the link status sits next to it', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  mock.stream.demo = (data) => ({ ...data, inputs: [{ type: 'gammity', id: 'main', from: ['hq'], stream: 'npo1' }] });
  await login(page, 'admin');
  await page.goto('/#/streams/demo/inputs');
  await page.getByRole('button', { name: 'Edit input main' }).click();
  const drawer = page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });

  // The live state of the pull, what the upstream says about the stream and what it does not share.
  const panel = drawer.locator('[data-link-input="main"]');
  await expect(panel).toContainText('Running');
  await expect(panel).toContainText('hq');
  await expect(panel).toContainText('NPO 1: H.264 1920x1080 25 fps, AAC nld');
  await expect(panel.locator('[data-hints]')).toHaveText('keyframes every 2 s, segments 6 s, on demand');
  await expect(panel.locator('[data-not-shared]')).toHaveText('Preview not shared by the upstream.');

  // The picker lists the catalogue of the upstream named in `from`; picking fills the field.
  const field = drawer.getByRole('combobox', { name: 'Stream at the upstream' });
  await expect(field).toHaveValue('npo1');
  await field.click();
  await field.fill('rtl');
  const option = page.getByRole('option', { name: /RTL 4/ });
  await expect(option).toBeVisible();
  await expect(page.getByRole('option', { name: /NPO 1/ })).toHaveCount(0);
  await option.click();
  await expect(field).toHaveValue('rtl4');
});

test('derived streams and parts are marked "from link" and have no edit controls', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  mock.rows.second = { origin };
  mock.rows.demo = {
    derived: [
      { kind: 'epg', id: 'epg', origin: { origin: 'link', reason: 'the input from hq' } },
      { kind: 'output', id: 'preview', origin: { origin: 'link', reason: 'the input from hq' } },
    ],
  };
  await login(page, 'admin');
  await page.goto('/#/streams');
  const second = page.getByRole('row').filter({ hasText: 'Second channel' });
  await expect(second.getByText('from link')).toBeVisible();

  await page.goto('/#/streams/demo');
  const parts = page.locator('[data-derived="parts"]');
  await expect(parts.locator('[data-derived-part="epg:epg"]')).toContainText('from link');
  await expect(parts.locator('[data-derived-part="output:preview"]')).toContainText('from link');
  await expect(parts.locator('[data-not-shared]')).toHaveText('Preview not shared by the upstream.');
});

test('an observer sees the nodes of the link and has nothing to change', async ({ browser }) => {
  const context = await browser.newContext();
  const page = await context.newPage();
  await mockLink(page, { link: linkConfig() });
  await login(page, 'observer');
  await page.goto('/#/nodes');
  await expect(page.locator('li[data-node="hq"]')).toContainText('Connected');
  await expect(page.getByRole('button', { name: 'Add node' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: /^More actions/ })).toHaveCount(0);
  await page.goto('/#/nodes/hq');
  await expect(page.getByText('Your role can look at this node, not change it.')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Remove' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Test connection' })).toHaveCount(0);
  await context.close();
});

test('Settings, Link and cluster keeps the own link settings and points to Nodes instead of a second editor', async ({ page }) => {
  await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/settings/link');
  const note = page.locator('[data-nodes-note]');
  await expect(note).toContainText('are on the');
  await expect(page.getByRole('heading', { name: 'Peers', exact: true })).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'Upstreams', exact: true })).toHaveCount(0);
  await note.getByRole('link', { name: 'Nodes' }).click();
  await expect(page).toHaveURL(/#\/nodes$/);
});
