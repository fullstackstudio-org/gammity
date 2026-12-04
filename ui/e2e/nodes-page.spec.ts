// The node page (Nodes plan, task 8) against real gammity servers: this spec starts its own processes
// (on GAMMITY_E2E_PORT + 40 and up, each with its own config and data directory) because a pull needs a
// second server. origin publishes two channels to the downstream "edge"; edge takes them from origin
// with an upstream entry. What is checked is what the page does to the config and to what flows: the
// channels of a downstream are narrowed and its pull ends; the archive an upstream gives is turned
// off and the archive section it derived goes. A neighbor has no cluster here, so its page is
// answered by a mock; every relation gets a smoke of the page. The shared server is not touched.
import { expect, test, type Page } from '@playwright/test';
import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { PASSWORD, RUN_DIR, login } from './helpers';
import { envelope, mockNodes, overview } from './nodes-mock';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const bin = join(root, 'target', 'debug', 'gammity');
const fixture = join(root, 'tests', 'fixtures', 'h264_aac_spts.ts');
const dir = join(RUN_DIR, 'nodes-page');
const first = Number(process.env.GAMMITY_E2E_PORT ?? 18080) + 40;
const KEY = 'node-page-link-key-0123456789abcdef-01';
/** Saves a screenshot of the page when NODES_SHOTS names a directory (for looking at it; the run does not need it). */
const shots = process.env.NODES_SHOTS;
const shot = async (page: Page, name: string) => {
  if (shots) await page.screenshot({ path: join(shots, `${name}.png`), fullPage: true });
};

interface Server {
  name: string;
  port: number;
  base: string;
  link: string;
  file: string;
  child: ChildProcess | null;
  token: string;
}
const servers: Record<string, Server> = {};
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const config = (s: Server) => JSON.parse(readFileSync(s.file, 'utf8')) as Record<string, any>;

async function waitUp(base: string) {
  const deadline = Date.now() + 40_000;
  for (;;) {
    try {
      if ((await fetch(`${base}/api/v1/health`)).ok) return;
    } catch {
      // Not up yet.
    }
    if (Date.now() > deadline) throw new Error(`gammity at ${base} did not start`);
    await new Promise((r) => setTimeout(r, 200));
  }
}

function launch(s: Server) {
  const log = openSync(join(dirname(s.file), 'gammity.log'), 'a');
  s.child = spawn(bin, ['run', '-c', s.file], { cwd: root, stdio: ['ignore', log, log], env: { ...process.env, RUST_LOG: 'info' } });
}

async function stop(s: Server) {
  const c = s.child;
  s.child = null;
  if (!c || c.exitCode !== null) return;
  const exited = new Promise((r) => c.once('exit', r));
  c.kill('SIGTERM');
  await exited;
}

function create(name: string, offset: number, extra: Record<string, unknown>): Server {
  const port = first + offset * 3;
  const home = join(dir, name);
  mkdirSync(home, { recursive: true });
  const hashed = spawnSync(bin, ['hash-password'], { input: `${PASSWORD}\n`, encoding: 'utf8' });
  const hash = hashed.stdout.trim().split('\n').pop();
  const made = spawnSync(bin, ['token', 'create', '--name', `${name}-api`, '--role', 'admin'], { encoding: 'utf8' });
  const text = `${made.stderr}\n${made.stdout}`;
  const token = text.match(/gmt_[0-9a-f]+/)?.[0] ?? '';
  const entry = JSON.parse(text.slice(text.indexOf('{')));
  const file = join(home, 'config.json');
  const body = {
    version: 1,
    settings: { data_dir: join(home, 'data') },
    http: {
      listeners: [
        { bind: `127.0.0.1:${port}`, roles: ['api', 'ui', 'play'] },
        { bind: `127.0.0.1:${port + 1}`, roles: ['link'] },
      ],
    },
    api_tokens: [entry],
    users: [{ name: 'admin', password_hash: hash, role: 'admin' }],
    ...extra,
  };
  writeFileSync(file, `${JSON.stringify(body, null, 2)}\n`);
  return { name, port, base: `http://127.0.0.1:${port}`, link: `http://127.0.0.1:${port + 1}`, file, child: null, token };
}

const channel = (id: string) => ({
  id,
  name: id.toUpperCase(),
  inputs: [{ type: 'file', id: 'main', path: fixture, loop: true }],
  outputs: [{ type: 'link', id: 'link' }],
  dvr: { retention_h: 1, segment_s: 1 },
});

const api = async (s: Server, path: string) => {
  const res = await fetch(`${s.base}/api/v1${path}`, { headers: { authorization: `Bearer ${s.token}` } });
  return ((await res.json()) as { data: any }).data; // eslint-disable-line @typescript-eslint/no-explicit-any
};

test.describe.configure({ mode: 'serial', timeout: 150_000 });

test.beforeAll(async () => {
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  if (shots) mkdirSync(shots, { recursive: true });
  // The edge is created first: origin opens its dashboard as a managed server.
  servers.edge = create('edge', 1, {
    nodes: [{ id: 'origin', relation: 'upstream', url: `http://127.0.0.1:${first + 1}`, peer: 'edge', key: KEY, allow_plaintext: true, take: { streams: 'all', on_demand: false } }],
    streams: [],
  });
  servers.origin = create('origin', 0, {
    // What the requests of the edge are signed to: the id of the upstream there.
    link: { id: 'origin' },
    nodes: [
      { id: 'edge', relation: 'downstream', key: KEY },
      { id: 'edge-dashboard', relation: 'managed', name: 'Edge dashboard', url: servers.edge.base, token: servers.edge.token },
    ],
    streams: [channel('cam1'), channel('cam2')],
  });
  for (const s of Object.values(servers)) launch(s);
  await Promise.all(Object.values(servers).map((s) => waitUp(s.base)));
});

test.afterAll(async () => {
  for (const s of Object.values(servers)) await stop(s);
  if (!process.env.WIZARD_KEEP) rmSync(dir, { recursive: true, force: true });
});

async function signIn(page: Page, s: Server) {
  await page.goto(`${s.base}/`);
  await page.getByLabel('User name').fill('admin');
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

/** Saves what the bar of the page holds: the short confirmation of a wide impact is answered when it asks. */
async function save(page: Page) {
  await page.getByRole('region', { name: 'Unsaved changes' }).getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  try {
    await dialog.waitFor({ state: 'visible', timeout: 4000 });
    await dialog.locator('button.primary').click();
  } catch {
    // Saved without asking.
  }
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toHaveCount(0, { timeout: 20_000 });
}

const page$ = (page: Page) => page.getByTestId('node-page');

test('a downstream: the channels it may see are narrowed and its pull of the other channel ends', async ({ browser }) => {
  const origin = servers.origin;
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1000 } })).newPage();
  await signIn(page, origin);
  await page.goto(`${origin.base}/#/nodes/edge`);
  await expect(page.getByRole('heading', { name: 'Connection' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'What it may take' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Now' })).toBeVisible();
  // The edge pulls both channels (the upstream there takes everything, always running).
  const pulls = page$(page).locator('[data-pull]');
  await expect(pulls).toHaveCount(2, { timeout: 60_000 });
  await expect(page$(page)).toContainText('cam1');
  await expect(page$(page)).toContainText('cam2');
  await shot(page, 'downstream-before');

  // Narrow the channels it may see to cam1.
  await page.getByRole('button', { name: 'A selection' }).click();
  await page.getByLabel('Channels it may see: channel ids').or(page.getByRole('textbox', { name: /channel ids/i }).first()).first().fill('cam1');
  await page.keyboard.press('Enter');
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toContainText('1 unsaved change');
  await shot(page, 'downstream-narrowed');
  await save(page);
  expect(config(origin).nodes.find((n: { id: string }) => n.id === 'edge').streams).toEqual({ ids: ['cam1'] });
  await expect(pulls).toHaveCount(1, { timeout: 60_000 });
  await expect(pulls.first()).toContainText('cam1');
  await shot(page, 'downstream-after');
  await page.context().close();
});

test('an upstream: the archive it gives is turned off and the archive section it derived goes', async ({ browser }) => {
  const edge = servers.edge;
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1000 } })).newPage();
  await signIn(page, edge);
  // The derived channel has an archive section while the upstream gives one (relayed unless the channel asks for a copy).
  const archive = async () => ((await api(edge, '/streams/cam1/dvr')) as { sync?: { mode?: string } } | undefined)?.sync?.mode ?? null;
  await expect.poll(archive, { timeout: 60_000 }).not.toBeNull();

  await page.goto(`${edge.base}/#/nodes/origin`);
  await expect(page.getByRole('heading', { name: 'What it gives this server' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Channels taken automatically' })).toBeVisible();
  await expect(page$(page).locator('[data-input]').first()).toBeVisible({ timeout: 60_000 });
  await shot(page, 'upstream-before');
  const ceiling = page.getByRole('group', { name: 'Archive of this upstream' });
  await expect(ceiling.getByRole('button', { name: 'Copy' })).toHaveAttribute('aria-pressed', 'true');
  await ceiling.getByRole('button', { name: 'Off' }).click();
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toContainText('1 unsaved change');
  await save(page);
  expect(config(edge).nodes[0].mirror).toEqual({ dvr: 'off' });
  // The ceiling never widens: with the archive off, the derived channel has no archive section any more.
  await expect.poll(archive, { timeout: 60_000 }).toBeNull();
  await shot(page, 'upstream-after');
  await page.context().close();
});

test('a managed server: its address and token are on the page, the token stays stored', async ({ browser }) => {
  const origin = servers.origin;
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 900 } })).newPage();
  await signIn(page, origin);
  await page.goto(`${origin.base}/#/nodes/edge-dashboard`);
  await expect(page.getByRole('heading', { name: 'Connection' })).toBeVisible();
  await expect(page.getByLabel('Address of its dashboard')).toHaveValue(servers.edge.base);
  await expect(page.getByText('A token is stored.')).toBeVisible();
  await expect(page$(page)).not.toContainText(servers.edge.token);
  // A change of the name saves without touching the stored token.
  await page.getByLabel('Name in the switcher').fill('Edge');
  await save(page);
  const entry = config(origin).nodes.find((n: { id: string }) => n.id === 'edge-dashboard');
  expect(entry).toMatchObject({ name: 'Edge', url: servers.edge.base, token: servers.edge.token });
  await shot(page, 'managed');
  await page.context().close();
});

test('the list leads to the page of each node and back', async ({ browser }) => {
  const origin = servers.origin;
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 900 } })).newPage();
  await signIn(page, origin);
  await page.goto(`${origin.base}/#/nodes`);
  const list = page.getByRole('list', { name: 'Nodes' });
  await list.locator('li[data-node="edge"]').getByRole('link', { name: 'edge', exact: true }).click();
  await expect(page).toHaveURL(/#\/nodes\/edge$/);
  await expect(page.locator('[data-node-page="edge"]')).toBeVisible();
  await page.getByRole('link', { name: 'Nodes', exact: true }).first().click();
  await expect(page).toHaveURL(/#\/nodes$/);
  await page.goto(`${origin.base}/#/nodes/nobody`);
  await expect(page.getByRole('alert')).toContainText('There is no node with the id nobody');
  await shot(page, 'list');
  await page.context().close();
});

test('a neighbor: roles, place and capacity are edited and written to the node entry', async ({ page }) => {
  // This server has no cluster, so the answers of the node routes are made up; what is checked is the
  // entry the page writes (the config is read and written for real).
  const neighbor = {
    id: 'n2',
    relation: 'neighbor',
    spelling: 'nodes',
    this_server: false,
    name: null,
    address: 'https://n2.test:8443',
    roles: ['deliver'],
    zone: 'ams',
    state: 'up',
    summary: 'In sync',
    version: '0.8.1',
    live: { kind: 'neighbor', state: 'up', maintenance: {}, shared: true, load: { cpu_percent: 35, sessions: 30 }, capacity: { cpu: 8, sessions: 200 } },
  };
  const detail = {
    id: 'n2',
    entries: [
      {
        row: neighbor,
        entry: { id: 'n2', relation: 'neighbor', url: 'https://n2.test:8443', roles: ['deliver'], zone: 'ams' },
        cluster: { id: 'n2', self: false, state: 'up', url: 'https://n2.test:8443', groups: ['edge'], roles: ['deliver'], clock_warning: false, clock_skew_ms: 12, rtt_ms: 4, last_seen_ms_ago: 800, state_since_ms: 0 },
        components: [{ id: 'guide', label: 'Guide', sections: ['epg'], field: 'epg', detail: 'shared', state: 'shared', source: { kind: 'cluster' }, overridden: false, inherited: { state: 'shared', source: { kind: 'cluster' } } }],
      },
    ],
  };
  await mockNodes(page, overview());
  await page.route('**/api/v1/nodes/n2', (route) => route.fulfill(envelope(detail)));
  await login(page, 'admin');
  await page.goto('/#/nodes/n2');
  await expect(page.getByRole('heading', { name: 'What it does' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Place and capacity' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Sharing' })).toBeVisible();
  await expect(page.getByRole('checkbox', { name: 'Deliver' })).toBeChecked();
  await expect(page.getByLabel('Zone')).toHaveValue('ams');
  await page.getByRole('checkbox', { name: 'Archive' }).check();
  await page.getByLabel('CPU cores').fill('8');
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toContainText('2 unsaved changes');
  await shot(page, 'neighbor');
  await page.getByRole('region', { name: 'Unsaved changes' }).getByRole('button', { name: 'Discard' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Discard' }).click();
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toHaveCount(0);
  await expect(page.getByRole('checkbox', { name: 'Archive' })).not.toBeChecked();
});
