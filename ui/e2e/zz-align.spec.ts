// Cluster alignment on the dashboard: the "Align across servers" section of a stream (switch,
// values, who to align with), the live line and member table from the `align` topic (mocked: the
// server under test is a single node), Tighten with its confirmation, and the bulk recipe.
// Named zz- so it runs after the other specs: the streams are added through the API first and
// removed at the end, so the other tests keep their two streams.
//
// With ALIGN_SHOTS=<dir> the test writes light-theme screenshots there.

import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { envelope, clusterConfig, type Obj } from './cluster-mock';
import { confirmSave, login, reviewAndSave } from './helpers';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const CONFIG = join(here, '.run', 'config.json');
const PASSWORD = 'e2e-password-1';
const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);
const SHOTS = process.env.ALIGN_SHOTS;

const fileStream = (id: string) => (JSON.parse(readFileSync(CONFIG, 'utf8')) as { streams: Obj[] }).streams.find((s) => s.id === id);
const shot = async (page: Page, name: string) => {
  if (!SHOTS) return;
  // The section sits at the top of the viewport; a dialog is open over it (viewport only, so fixed bars stay in place).
  const region = page.getByRole('region', { name: 'Align across servers' });
  if ((await region.count()) > 0) await region.scrollIntoViewIfNeeded();
  await page.setViewportSize({ width: 1280, height: 1100 });
  await page.waitForTimeout(500);
  await page.screenshot({ path: join(SHOTS, `${name}.png`) });
};

async function admin(playwright: { request: { newContext: (o: { baseURL: string }) => Promise<APIRequestContext> } }) {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const reply = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await reply.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const rev = async () => ((await (await api.get('/api/v1/config')).json()) as { revision: string }).revision;
  return { api, csrf, rev };
}

const IDS = ['al-a', 'al-b', 'al-c', 'al-d'];
const input = () => ({ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true });

test.beforeAll(async ({ playwright }) => {
  const { api, csrf, rev } = await admin(playwright);
  for (const id of IDS) {
    const data = { id, name: `Align ${id.slice(-1).toUpperCase()}`, inputs: [input()], outputs: [] };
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

const section = (page: Page) => page.getByRole('region', { name: 'Align across servers' });

test('enable on one stream: values and the choice of servers round-trip through the saved config', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/al-a/cluster');
  const align = section(page);
  await expect(align).toBeVisible();
  // Off: one switch and nothing else.
  await expect(align.getByLabel('Shortest delay')).toHaveCount(0);
  await shot(page, '1-section-off');

  await align.getByRole('switch', { name: /same moment on every server/ }).check();
  await expect(align.getByRole('radio', { name: 'All servers that run this channel' })).toBeChecked();
  await align.getByLabel('Shortest delay').fill('3');
  await align.getByLabel('Longest delay').fill('45');
  await align.getByLabel('Longest delay').press('Tab');
  await expect(align).toContainText('Save to start aligning');

  await reviewAndSave(page);
  await expect.poll(() => fileStream('al-a')?.align).toEqual({ min_s: 3, max_s: 45 });

  // Reload: the switch is on and the values are the ones saved.
  await page.reload();
  await expect(section(page).getByLabel('Shortest delay')).toHaveValue('3');
  await expect(section(page).getByLabel('Longest delay')).toHaveValue('45');

  // Change one value, the other stays; More options holds the rest.
  await section(page).getByLabel('Longest delay').fill('60');
  await section(page).getByLabel('Longest delay').press('Tab');
  await section(page).getByRole('button', { name: /More options/ }).click();
  await expect(section(page).getByLabel('Counts as aligned within')).toBeVisible();
  await reviewAndSave(page);
  await expect.poll(() => fileStream('al-a')?.align).toEqual({ min_s: 3, max_s: 60 });

  // Off again: the section leaves the file.
  await section(page).getByRole('switch', { name: /same moment on every server/ }).uncheck();
  await reviewAndSave(page);
  await expect.poll(() => fileStream('al-a')?.align).toBeUndefined();
});

test('bulk: turn alignment on for three streams, change a value, turn it off', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+bulk?ids=al-b,al-c,al-d');
  const recipes = page.getByRole('region', { name: 'Common changes' });
  await expect(recipes).toBeVisible();
  await shot(page, '4-bulk-recipes');
  await recipes.getByRole('button', { name: 'Align across servers' }).click();
  let form = page.getByRole('dialog', { name: 'Align across servers' });
  await expect(form).toContainText('For 3 streams');
  await form.getByLabel('Shortest delay (s)').fill('4');
  await form.getByLabel('Longest delay (s)').fill('40');
  await shot(page, '5-bulk-form');
  await form.getByRole('button', { name: /Review|Save/ }).click();
  const review = page.getByRole('dialog', { name: 'Align across servers: 3 streams' });
  await expect(review.locator('details.stream')).toHaveCount(3);
  await review.getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => ['al-b', 'al-c', 'al-d'].map((id) => fileStream(id)?.align)).toEqual([
    { with: [], min_s: 4, max_s: 40 },
    { with: [], min_s: 4, max_s: 40 },
    { with: [], min_s: 4, max_s: 40 },
  ]);

  // Change only the longest delay: the shortest stays.
  await page.goto('/#/streams/+bulk?ids=al-b,al-c,al-d');
  await page.getByRole('region', { name: 'Common changes' }).getByRole('button', { name: 'Align across servers' }).click();
  form = page.getByRole('dialog', { name: 'Align across servers' });
  await form.getByLabel('What to do').selectOption('change');
  await form.getByLabel('Longest delay (s)').fill('50');
  await form.getByRole('button', { name: /Review|Save/ }).click();
  await page.getByRole('dialog', { name: /Align across servers: 3 streams/ }).getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => fileStream('al-b')?.align).toEqual({ with: [], min_s: 4, max_s: 50 });

  // Turn it off.
  await page.goto('/#/streams/+bulk?ids=al-b,al-c,al-d');
  await page.getByRole('region', { name: 'Common changes' }).getByRole('button', { name: 'Align across servers' }).click();
  form = page.getByRole('dialog', { name: 'Align across servers' });
  await form.getByLabel('What to do').selectOption('off');
  await form.getByRole('button', { name: /Review|Save/ }).click();
  await page.getByRole('dialog', { name: /Align across servers: 3 streams/ }).getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => ['al-b', 'al-c', 'al-d'].map((id) => fileStream(id)?.align)).toEqual([undefined, undefined, undefined]);
});

// ---- the live part: a mocked cluster ----------------------------------------------------------

const member = (node: string, extra: Obj = {}): Obj => ({ node, present: true, state: 'aligned', delay_ms: 21000, lag_ms: 12000, floor_ms: 3000, max_ms: 45000, error_ms: 30, ...extra });

const alignTopic = (): Obj => ({
  controller: 'n1',
  decider: true,
  node: 'n1',
  streams: [],
  sets: [
    {
      key: 'demo',
      generation: 4,
      target_ms: 45000,
      spread_ms: 60,
      present: 3,
      aligned: 2,
      worst_error_ms: 45,
      members: [
        member('n1', { delay_ms: 45000, lag_ms: 0 }),
        member('n2', { delay_ms: 33000 }),
        member('n3', { state: 'converging', delay_ms: 12000, lag_ms: 30000 }),
        { node: 'n4', present: false, state: 'absent', lag_ms: 30000 },
      ],
    },
  ],
});

const alignOfStream = (): Obj => ({
  key: 'demo',
  state: 'converging',
  delay_ms: 30000,
  target_delay_ms: 33000,
  error_ms: -1200,
  floor_ms: 3000,
  max_ms: 45000,
  lag_ms: 0,
  buffer_bytes: 8_000_000,
  decider: 'n1',
  plan_age_ms: 0,
  generation: 4,
  gaps: 0,
  retargets: 1,
  steps_drop: 0,
  steps_wait: 2,
});

async function mockAlign(page: Page) {
  const posts: { path: string; body: unknown }[] = [];
  const puts: Obj[] = [];
  let topic = alignTopic();
  const sockets: { send: (m: string) => void }[] = [];
  await page.routeWebSocket(/\/api\/v1\/ws/, (ws) => {
    const server = ws.connectToServer();
    sockets.push(ws);
    ws.onMessage((m) => {
      server.send(m);
      try {
        const j = JSON.parse(String(m)) as { type?: string; topics?: string[] };
        if (j.type === 'subscribe' && j.topics?.includes('align')) ws.send(JSON.stringify({ type: 'align.snapshot', ...topic }));
      } catch {
        // Not JSON.
      }
    });
    server.onMessage((m) => {
      try {
        const j = JSON.parse(String(m)) as { type?: string; stream?: string; status?: Obj };
        // The server under test has no cluster: its own (empty) align messages never reach the page.
        if (String(j.type).startsWith('align.')) return;
        if (j.type === 'stream.detail' && j.stream === 'demo' && j.status) {
          j.status.align = alignOfStream();
          ws.send(JSON.stringify(j));
          return;
        }
      } catch {
        // Passed on as it is.
      }
      ws.send(m);
    });
  });
  await page.route('**/api/v1/config', async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    json.data.config.cluster = clusterConfig();
    const demo = (json.data.config.streams as Obj[]).find((s) => s.id === 'demo');
    if (demo) demo.align = { min_s: 3, max_s: 45 };
    return route.fulfill({ response, json });
  });
  await page.route(/\/api\/v1\/streams\/demo\/status$/, async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    json.data.align = alignOfStream();
    return route.fulfill({ response, json });
  });
  await page.route(/\/api\/v1\/streams\/demo\/align\/retarget$/, (route) => {
    posts.push({ path: new URL(route.request().url()).pathname, body: route.request().postDataJSON() });
    return route.fulfill(envelope({ action: 'tighten', keys: ['demo'] }));
  });
  await page.route(/\/api\/v1\/streams\/demo$/, async (route) => {
    if (route.request().method() === 'GET') {
      const response = await route.fetch();
      const json = await response.json();
      json.data.align = { min_s: 3, max_s: 45 };
      return route.fulfill({ response, json });
    }
    if (route.request().method() !== 'PUT') return route.fallback();
    puts.push(route.request().postDataJSON());
    return route.fulfill(envelope({ revision: 'rev-2' }, 'rev-2'));
  });
  await page.route(/\/api\/v1\/streams\/demo\/plan(\?.*)?$/, (route) =>
    route.fulfill(envelope({ base_revision: 'rev-1', severity: 'none', summary: 'No stream restarts.', items: [], validation: { valid: true, problems: [] } })),
  );
  return {
    posts,
    puts,
    push(next: Obj) {
      topic = next;
      for (const s of sockets) s.send(JSON.stringify({ type: 'align.update', ...topic }));
    },
  };
}

test('the live line and the member table come from the align topic, and Tighten names the skip before it asks', async ({ page }) => {
  const mock = await mockAlign(page);
  await login(page, 'admin');
  await page.goto('/#/streams/demo/cluster');
  const align = section(page);
  await expect(align.locator('[data-align="state"]')).toHaveText('Catching up');
  await expect(align.locator('[data-align="line"]')).toContainText('30.0 s of the 33.0 s asked (3.0 s to go)');
  await expect(align.locator('[data-align="set"]')).toContainText('The group sends 45.0 s after the earliest server');

  const table = align.getByRole('table', { name: 'Servers in this group' });
  await expect(table.locator('tbody tr')).toHaveCount(4);
  await expect(table.locator('tr[data-member="n1"]')).toContainText('(this server)');
  await expect(table.locator('tr[data-member="n2"]')).toContainText('33.0 s');
  await expect(table.locator('tr[data-member="n2"]')).toContainText('+12.0 s');
  await expect(table.locator('tr[data-member="n3"]')).toContainText('Catching up');
  // An absent member shows its name, its last known lag and nothing else.
  await expect(table.locator('tr[data-member="n4"]')).toContainText('Absent');
  await expect(table.locator('tr[data-member="n4"]')).not.toContainText('Aligned');
  await shot(page, '2-section-on-with-members');

  // The topic is live: a later message changes the table.
  const next = alignTopic();
  (next.sets as Obj[])[0].members[2] = member('n3', { state: 'behind', reason: 'too_far_behind', delay_ms: 3000, lag_ms: 52000 });
  mock.push(next);
  await expect(table.locator('tr[data-member="n3"]')).toContainText('+52.0 s');
  await expect(table.locator('tr[data-member="n3"]')).toContainText('Behind');
  await expect(table.locator('tr[data-member="n3"]')).toContainText('too late');
  mock.push(alignTopic());
  await expect(table.locator('tr[data-member="n3"]')).toContainText('Catching up');

  // Tighten: the confirmation names the skip (45 s now, 33 s fits the three that are here) and nothing is sent until it is confirmed.
  await align.getByRole('button', { name: 'Tighten', exact: true }).click();
  const ask = page.getByRole('dialog', { name: 'Tighten this channel?' });
  await expect(ask).toContainText('from 45.0 s to about 33.0 s');
  await expect(ask).toContainText('skips about 12.0 s');
  await expect(ask).toContainText('Servers that are absent are not counted');
  await shot(page, '3-tighten-confirmation');
  expect(mock.posts).toEqual([]);
  await ask.getByRole('button', { name: 'Cancel' }).click();
  expect(mock.posts).toEqual([]);

  await align.getByRole('button', { name: 'Tighten', exact: true }).click();
  await page.getByRole('dialog', { name: 'Tighten this channel?' }).getByRole('button', { name: 'Tighten', exact: true }).click();
  await expect.poll(() => mock.posts.length).toBe(1);
  expect(mock.posts[0]).toEqual({ path: '/api/v1/streams/demo/align/retarget', body: { action: 'tighten' } });
});

test('align with: pick servers and groups from the cluster, and the choice is saved with the stream', async ({ page }) => {
  const mock = await mockAlign(page);
  await login(page, 'admin');
  await page.goto('/#/streams/demo/cluster');
  const align = section(page);
  await align.getByRole('radio', { name: 'Only these servers and groups' }).check();
  // This server (n1) is not offered; the others and the groups are.
  await align.getByLabel('Servers and groups to align with').click();
  const options = page.getByRole('option');
  await expect(options.filter({ hasText: /\bn1\b/ })).toHaveCount(0);
  await options.filter({ hasText: /edge/ }).first().click();
  await expect(align.getByText('edge').first()).toBeVisible();
  await align.getByLabel('Longest delay').fill('50');
  await align.getByLabel('Longest delay').press('Tab');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await confirmSave(page);
  await expect.poll(() => mock.puts.length).toBe(1);
  expect((mock.puts[0] as Obj).align).toEqual({ min_s: 3, max_s: 50, with: ['edge'] });
});
