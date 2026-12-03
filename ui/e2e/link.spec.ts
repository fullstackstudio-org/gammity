// The gammity link in the dashboard (task 15L.12), against the real dashboard server with the link
// state mocked: the server under test has no link peers, so the config, the `link` WebSocket topic
// and the test endpoints are answered here (see `mockLink`). What is checked is what the
// dashboard does with them: every write goes through the review dialog with the revision it was
// opened at, a key is made in the browser and never leaves it except in the saved entry, a refused
// upstream shows its reason, derived parts are marked, and the mirror lag shows.
import { expect, test, type Page } from '@playwright/test';
import { login } from './helpers';
import { envelope, linkConfig, mockLink, origin, overview, now, type Obj } from './link-mock';

const dialog = (page: Page, name: string | RegExp) => page.getByRole('dialog', { name });

/** "Add a peer" and "Add an upstream" are one dialog each; the hand-made forms sit under More options or Advanced. */
async function byHand(page: Page, opener: string, inside: string | RegExp) {
  await page.getByRole('button', { name: opener }).click();
  const d = dialog(page, opener === 'Add a peer' ? 'Add a peer' : 'Connect with a code');
  // "Add a peer" keeps the hand-made form under More options; "Connect with a code" under Advanced.
  await d.getByRole('button', { name: opener === 'Add a peer' ? /^More options/ : /^Advanced/ }).click();
  await d.getByRole('button', { name: inside }).click();
}

test('a peer set up by hand: the key is made for it, reviewed without the key, saved with the revision of the review, handed over once', async ({ page }) => {
  const mock = await mockLink(page);
  await login(page, 'admin');
  await page.goto('/#/cluster/link');
  await byHand(page, 'Add a peer', 'Set up by hand with a key');
  const drawer = dialog(page, 'Add a peer');
  await drawer.getByLabel('Peer id').fill('edge-2');
  await drawer.getByRole('button', { name: 'Save', exact: true }).click();

  // The review shows the entry with the key as a word, the plan of the server, and nothing is written yet.
  const review = dialog(page, 'Add peer edge-2');
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"id": "edge-2"');
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('(new key)');
  await expect(review).not.toContainText(/[0-9a-f]{64}/);
  await expect(review).toContainText('No stream restarts.');
  expect(mock.puts).toHaveLength(0);
  await review.getByRole('button', { name: /^Save/ }).click();

  expect(mock.puts).toHaveLength(1);
  expect(mock.puts[0].ifMatch).toBe('rev-1');
  const key = String((mock.puts[0].body.link?.peers as Obj[])[0].key);
  expect(key).toMatch(/^[0-9a-f]{64}$/);
  expect(mock.puts[0].body.link?.peers).toEqual([{ id: 'edge-2', key }]);

  // The hand-over for the other server: the key once, the entry to paste there, the address to edit.
  const handover = dialog(page, 'Give this to the other server');
  await expect(handover).toBeVisible();
  await expect(handover.getByRole('textbox', { name: 'Key', exact: true })).toHaveValue(key);
  await expect(handover.getByRole('textbox', { name: 'Your peer id' })).toHaveValue('edge-2');
  await expect(handover.getByLabel('Entry for the other server')).toContainText('"peer": "edge-2"');
  await expect(handover.getByLabel("Address of this server's link listener")).toHaveValue(new URL(page.url()).origin);
  await handover.getByRole('button', { name: 'I have copied it' }).click();
  await expect(handover).toBeHidden();

  // The key went into the saved entry (and the plan of that same change) and nowhere else.
  const where = mock.sent(key).filter((s) => !s.startsWith('PUT /api/v1/config') && !s.startsWith('POST /api/v1/config/plan'));
  expect(where, `the key was sent to ${where.join(', ')}`).toEqual([]);
});

test('an upstream is added with Save and test: reviewed, saved, tested', async ({ page }) => {
  const mock = await mockLink(page);
  await login(page, 'admin');
  await page.goto('/#/cluster/link');
  await byHand(page, 'Connect with a code', /by hand/);
  const drawer = dialog(page, 'Add an upstream');
  await drawer.getByLabel('Name').fill('hq');
  await drawer.getByLabel('Address of the other server').fill('https://hq.example.com:8443');
  await drawer.getByLabel('Your peer id there').fill('edge-2');
  await drawer.getByLabel('Key', { exact: true }).fill('k'.repeat(40));
  await drawer.getByRole('button', { name: 'Save & test' }).click();

  const review = dialog(page, 'Add upstream hq');
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"url": "https://hq.example.com:8443"');
  await expect(review).not.toContainText('k'.repeat(40));
  await review.getByRole('button', { name: /^Save/ }).click();

  expect(mock.puts).toHaveLength(1);
  expect(mock.puts[0].ifMatch).toBe('rev-1');
  expect(mock.puts[0].body.link?.upstreams).toEqual([{ id: 'hq', url: 'https://hq.example.com:8443', peer: 'edge-2', key: 'k'.repeat(40) }]);
  await expect(page.getByRole('status').filter({ hasText: 'Upstream hq: test passed' })).toBeVisible();
  expect(mock.tests).toHaveLength(1);
  expect(mock.tests[0].path).toBe('/api/v1/link/upstreams/test');
});

test('a wrong URL and a short key are refused in words, and a conflict reviews the change again against the latest config', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/cluster/link');
  await byHand(page, 'Connect with a code', /by hand/);
  const drawer = dialog(page, 'Add an upstream');
  await drawer.getByLabel('Name').fill('lab');
  await drawer.getByLabel('Address of the other server').fill('http://lab.example.com');
  await drawer.getByLabel('Your peer id there').fill('edge-1');
  await drawer.getByLabel('Key', { exact: true }).fill('short');
  await drawer.getByRole('button', { name: 'Save & test' }).click();
  await expect(drawer.getByText('A plain http:// address needs "Allow plain HTTP" in the advanced settings.')).toBeVisible();
  await drawer.getByLabel('Address of the other server').fill('https://lab.example.com');
  await drawer.getByLabel('Key', { exact: true }).fill('l'.repeat(40));

  // Another writer saves first: the write is refused with a conflict.
  await page.route('**/api/v1/config', async (route) => {
    if (route.request().method() !== 'PUT') return route.fallback();
    mock.revision = 'rev-other';
    return route.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'revision_conflict', message: 'changed' }, revision: 'rev-other' }) });
  });
  await drawer.getByRole('button', { name: 'Save', exact: true }).click();
  await dialog(page, 'Add upstream lab').getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('The configuration changed in the meantime. Review the change again against the latest version.')).toBeVisible();
  // The review is open again, against the latest revision; nothing was written.
  await expect(dialog(page, 'Add upstream lab')).toBeVisible();
  expect(mock.puts).toHaveLength(0);
});

test('a refused upstream shows why, the pulls show their bit rate, and an update replaces the state (last wins)', async ({ page }) => {
  const mock = await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/cluster/link');

  const dr = page.getByRole('row').filter({ hasText: 'dr' }).filter({ hasText: 'https://dr.example.com' });
  await expect(dr).toContainText('Key refused');
  await expect(dr.locator('[data-reason]')).toHaveText('the other server refused the key: unknown peer or wrong key');
  await expect(dr).toContainText('The clocks differ by 31 s');
  const hq = page.getByRole('row').filter({ hasText: 'https://hq.example.com:8443' });
  await expect(hq).toContainText('Connected');
  await expect(hq).toContainText('gammity 0.4.0');
  await expect(hq).toContainText('Catch-up');

  // Peers, with the pull of a peer; the mirror rule with the number of streams it derives.
  const peer = page.getByRole('row').filter({ hasText: 'edge-1' }).first();
  await expect(peer).toContainText('Pulling 1 stream');
  await expect(page.getByRole('row').filter({ hasText: 'all-hq' })).toContainText('12');
  await expect(page.getByRole('row', { name: /edge-1/ }).filter({ hasText: 'demo' })).toContainText('HTTP');

  // Two updates arrive within a second: only the newest state counts, and a bit rate appears.
  const first = overview();
  const second = overview({
    sessions: [{ id: 7, peer: 'edge-1', stream: 'demo', transport: 'http', address: '192.0.2.7', bytes: 6_000_000, since_ms: now - 90_000 }],
  });
  (second.upstreams as Obj[])[1] = { ...(second.upstreams as Obj[])[1], state: 'up', error: null, hint: null, share: ['ts'] };
  mock.push(first);
  mock.push(second);
  await expect(dr).toContainText('Connected');
  await expect(dr.locator('[data-reason]')).toHaveCount(0);
  // The bit rate needs two counters a measurable time apart.
  await page.waitForTimeout(1100);
  mock.push({ ...second, sessions: [{ id: 7, peer: 'edge-1', stream: 'demo', transport: 'http', address: '192.0.2.7', bytes: 7_000_000, since_ms: now - 90_000 }] });
  await expect(page.locator('[data-pull="7"]')).toContainText(/\d bit\/s|kbit\/s|Mbit\/s/);
  await expect(page.locator('[data-pull="7"]')).not.toContainText('Gbit/s');

  // Ending a pull asks first and calls the server.
  let closed = false;
  await page.route('**/api/v1/link/sessions/7', (route) => {
    closed = true;
    return route.fulfill(envelope({ closed: true }));
  });
  await page.locator('[data-pull="7"]').getByRole('button', { name: 'Disconnect' }).click();
  await page.locator('[data-pull="7"]').locator('[data-confirm-action]').click();
  await expect.poll(() => closed).toBe(true);
});

test('the mirror lag of an archive over the link shows with its state', async ({ page }) => {
  await mockLink(page, { link: linkConfig() }).then((mock) => {
    mock.streams.second = { dvr: { retention_h: 1, segment_s: 1, sync: { mode: 'mirror' } } };
  });
  await login(page, 'admin');
  await page.goto('/#/cluster/link');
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

test('an observer sees the link and has nothing to change', async ({ browser }) => {
  const context = await browser.newContext();
  const page = await context.newPage();
  await mockLink(page, { link: linkConfig() });
  await login(page, 'observer');
  await page.goto('/#/cluster/link');
  await expect(page.getByRole('row').filter({ hasText: 'https://hq.example.com:8443' })).toContainText('Connected');
  await expect(page.getByRole('button', { name: /^Add (peer|upstream|rule)/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Edit', exact: false })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Remove' })).toHaveCount(0);
  await context.close();
});

test('the same view is in Settings, Link and cluster, above the form', async ({ page }) => {
  await mockLink(page, { link: linkConfig() });
  await login(page, 'admin');
  await page.goto('/#/settings/link');
  await expect(page.getByRole('heading', { name: 'Peers', exact: true })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Upstreams', exact: true })).toBeVisible();
  await expect(page.getByRole('row').filter({ hasText: 'https://dr.example.com' })).toContainText('Key refused');
});
