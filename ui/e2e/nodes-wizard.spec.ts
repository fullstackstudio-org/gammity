// The Add node wizard (Nodes plan, task 7) against real gammity servers: this spec starts its own
// processes (on ports of this worker, PORT + 2 to + 7 and + 12 to + 17, each with its own config and data directory) because
// pairing needs a second server. Upstream and downstream by code, a neighbor joining a cluster that
// the first server starts from the wizard, a managed server added with a token test, and insecure
// pairing, which both servers have to allow. The shared server of the other specs is not touched.
import { expect, test, type Locator, type Page } from './test';
import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { PASSWORD } from './helpers';
import { PORT, sideDir } from './worker';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const bin = join(root, 'target', 'debug', 'gammity');
const dir = sideDir('nodes-wizard');
// Three ports per server (api, link, cluster), clear of the ones other specs of this worker bind
// (+1, +10, +11, +19).
const BASES = [2, 5, 12, 15];
/** Saves a screenshot of a dialog when WIZARD_SHOTS names a directory (for looking at the steps). */
const shots = process.env.WIZARD_SHOTS;
const shot = async (target: Locator, name: string) => {
  if (shots) await target.screenshot({ path: join(shots, `${name}.png`) });
};

interface Server {
  name: string;
  port: number;
  base: string;
  /** The listeners of the link and the cluster. */
  link: string;
  cluster: string;
  file: string;
  child: ChildProcess | null;
  token: string;
}

const servers: Record<string, Server> = {};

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
  // The log of each server stays next to its config (it is removed with the directory), for a failure to be read.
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

async function restart(s: Server) {
  await stop(s);
  launch(s);
  await waitUp(s.base);
}

function create(name: string, offset: number): Server {
  const port = PORT + BASES[offset];
  const home = join(dir, name);
  mkdirSync(home, { recursive: true });
  const hashed = spawnSync(bin, ['hash-password'], { input: `${PASSWORD}\n`, encoding: 'utf8' });
  const hash = hashed.stdout.trim().split('\n').pop();
  // An API token of this server, for the managed test (another server opens this one with it).
  const made = spawnSync(bin, ['token', 'create', '--name', `${name}-managed`, '--role', 'operator'], { encoding: 'utf8' });
  const text = `${made.stderr}\n${made.stdout}`;
  const token = text.match(/gmt_[0-9a-f]+/)?.[0] ?? '';
  const entry = JSON.parse(text.slice(text.indexOf('{')));
  const file = join(home, 'config.json');
  const config = {
    version: 1,
    settings: { data_dir: join(home, 'data') },
    http: {
      listeners: [
        { bind: `127.0.0.1:${port}`, roles: ['api', 'ui', 'play'] },
        { bind: `127.0.0.1:${port + 1}`, roles: ['link'] },
        { bind: `127.0.0.1:${port + 2}`, roles: ['cluster'] },
      ],
    },
    api_tokens: [entry],
    users: [{ name: 'admin', password_hash: hash, role: 'admin' }],
    streams: [],
  };
  writeFileSync(file, `${JSON.stringify(config, null, 2)}\n`);
  return { name, port, base: `http://127.0.0.1:${port}`, link: `http://127.0.0.1:${port + 1}`, cluster: `http://127.0.0.1:${port + 2}`, file, child: null, token };
}

const config = (s: Server) => JSON.parse(readFileSync(s.file, 'utf8')) as Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

test.describe.configure({ mode: 'serial' });

test.beforeAll(async () => {
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  if (shots) mkdirSync(shots, { recursive: true });
  // origin: publishes channels (a downstream asks it for a code, then it starts a cluster);
  // edge: takes channels from it; member: joins the cluster of origin; studio: opened as a managed server.
  for (const [i, name] of ['origin', 'edge', 'member', 'studio'].entries()) servers[name] = create(name, i);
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

/** Opens the wizard from the empty list or from the toolbar. */
async function openWizard(page: Page, s: Server) {
  await page.goto(`${s.base}/#/nodes`);
  await page.getByRole('button', { name: 'Add node' }).first().click();
  const wizard = page.getByRole('dialog', { name: 'Add node' });
  await expect(wizard).toBeVisible();
  return wizard;
}

/** The address of this server as the other reaches it: the loopback listener of the role the test servers have. */
async function ownAddress(wizard: Locator, s: Server, role: 'link' | 'cluster') {
  await wizard.getByLabel('Reachable for the other server at').selectOption({ label: 'Other address…' });
  await wizard.getByLabel('Other address').fill(s[role]);
}

const steps = (wizard: Locator) => wizard.getByRole('list', { name: 'Steps' }).getByRole('listitem');

test('the first step offers the four relations as cards; choosing one goes on at once', async ({ page }) => {
  await signIn(page, servers.origin);
  const wizard = await openWizard(page, servers.origin);
  await expect(wizard.getByRole('radio')).toHaveCount(4);
  await expect(wizard.getByRole('radio').nth(0)).toContainText('Upstream');
  await expect(wizard.getByRole('radio').nth(1)).toContainText('Downstream');
  await expect(wizard.getByRole('radio').nth(2)).toContainText('Neighbor');
  await expect(wizard.getByRole('radio').nth(3)).toContainText('Managed');
  await shot(wizard, '1-relation');
  await wizard.getByRole('radio', { name: /Upstream/ }).click();
  await expect(steps(wizard)).toHaveText(['1 What is it', '2 Connect', '3 What is shared', '4 Check']);
  await expect(wizard.getByLabel('Join code')).toBeVisible();
  await shot(wizard, '2-upstream-connect');
  // A managed server has nothing to share: three steps.
  await wizard.getByRole('button', { name: 'Back' }).click();
  await wizard.getByRole('radio', { name: /Managed/ }).click();
  await expect(steps(wizard)).toHaveText(['1 What is it', '2 Connect', '3 Check']);
});

test('a downstream makes a code and an upstream pastes it; both servers have to allow insecure pairing', async ({ browser }) => {
  const origin = servers.origin;
  const edge = servers.edge;
  const a = await (await browser.newContext()).newPage();
  const b = await (await browser.newContext()).newPage();
  await signIn(a, origin);
  await signIn(b, edge);

  // origin: Downstream. The listener is plain http, so the code is refused until insecure pairing is allowed.
  const downstream = await openWizard(a, origin);
  await downstream.getByRole('radio', { name: /Downstream/ }).click();
  await ownAddress(downstream, origin, 'link');
  await shot(downstream, '3-downstream-connect');
  await downstream.getByRole('button', { name: 'Next' }).click();
  await expect(downstream.getByText('Channels it may see')).toBeVisible();
  await shot(downstream, '4-downstream-share');
  await downstream.getByRole('button', { name: 'Next' }).click();
  await expect(downstream.getByLabel('Name here')).toHaveAttribute('placeholder', 'downstream-1');
  await downstream.getByLabel('Name here').fill('edge');
  await shot(downstream, '5-downstream-check');
  await downstream.getByRole('button', { name: 'Make code' }).click();
  await expect(downstream.getByRole('alert')).toContainText('plain HTTP');
  await downstream.getByRole('button', { name: 'Allow insecure pairing' }).click();
  // Back on Connect with More options open; the switch sits there.
  const insecure = downstream.getByRole('switch', { name: 'Allow insecure pairing' });
  await expect(insecure).toBeVisible();
  await insecure.click();
  await downstream.getByRole('button', { name: 'Next' }).click();
  await downstream.getByRole('button', { name: 'Next' }).click();
  await downstream.getByRole('button', { name: 'Make code' }).click();
  const code = await downstream.getByRole('textbox', { name: 'Join code' }).inputValue();
  expect(code).toMatch(/^gmj1-/);
  await expect(downstream.locator('[data-waiting="waiting"]')).toContainText('Waiting for the other server');
  await shot(downstream, '6-downstream-code');

  // edge: Upstream by code: paste, Next, Next, Save. Without the switch the other side refuses too.
  const upstream = await openWizard(b, edge);
  await upstream.getByRole('radio', { name: /Upstream/ }).click();
  await upstream.getByLabel('Join code').fill(code);
  await expect(upstream.locator('[data-code-kind="link"]')).toContainText('known there as "edge"');
  await upstream.getByRole('button', { name: 'Next' }).click();
  await expect(upstream.getByText('Archive', { exact: true })).toBeVisible();
  await shot(upstream, '7-upstream-share');
  await upstream.getByRole('button', { name: 'Next' }).click();
  await shot(upstream, '8-upstream-check');
  await upstream.getByRole('button', { name: 'Save' }).click();
  await expect(upstream.getByRole('alert')).toContainText('plain HTTP');
  await upstream.getByRole('button', { name: 'Allow insecure pairing' }).click();
  await upstream.getByRole('switch', { name: 'Allow insecure pairing' }).click();
  await upstream.getByRole('button', { name: 'Next' }).click();
  await upstream.getByRole('button', { name: 'Next' }).click();
  await upstream.getByRole('button', { name: 'Save' }).click();
  await expect(upstream.getByText('Connected.')).toBeVisible();
  await shot(upstream, '9-upstream-done');
  await upstream.getByRole('button', { name: 'Done' }).click();

  // origin: the code step turns into the new node by itself.
  await expect(downstream.locator('[data-waiting="connected"]')).toContainText('edge', { timeout: 20_000 });
  await shot(downstream, '10-downstream-connected');
  await downstream.getByRole('button', { name: 'Done' }).click();

  // Both lists show the other server, written as a node on each side.
  await expect(a.getByRole('list', { name: 'Nodes' }).locator('li[data-node="edge"]')).toContainText('Downstream');
  await expect(b.getByRole('list', { name: 'Nodes' }).locator('li[data-node]').first()).toContainText('Upstream');
  expect(config(origin).nodes).toEqual([expect.objectContaining({ id: 'edge', relation: 'downstream' })]);
  expect(config(edge).nodes).toEqual([expect.objectContaining({ id: 'upstream-1', relation: 'upstream', mirror: { dvr: 'proxy' } })]);
  await a.context().close();
  await b.context().close();
});

test('start a cluster here from the wizard, then a neighbor joins it with a code', async ({ browser }) => {
  const origin = servers.origin;
  const member = servers.member;
  let a = await (await browser.newContext()).newPage();
  const c = await (await browser.newContext()).newPage();
  await signIn(a, origin);
  await signIn(c, member);

  // origin: Neighbor on a server without a cluster: start one (it shares guide sources and profiles by default).
  let wizard = await openWizard(a, origin);
  await wizard.getByRole('radio', { name: /Neighbor/ }).click();
  await expect(wizard.getByRole('radio', { name: /Start a cluster here/ })).toBeChecked();
  await ownAddress(wizard, origin, 'cluster');
  // A plain http address needs the switch before Next.
  await expect(wizard.getByRole('button', { name: 'Next' })).toBeDisabled();
  await wizard.getByRole('switch', { name: 'Allow plain http between the nodes' }).click();
  await shot(wizard, '11-start-cluster-connect');
  await wizard.getByRole('button', { name: 'Next' }).click();
  await expect(wizard.getByRole('switch', { name: 'Guide sources' })).toBeChecked();
  await expect(wizard.getByRole('switch', { name: 'Transcoding profiles' })).toBeChecked();
  await shot(wizard, '12-start-cluster-share');
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByRole('button', { name: 'Start cluster' }).click();
  await expect(wizard.getByText('Restart gammity')).toBeVisible();
  await shot(wizard, '13-start-cluster-done');
  await wizard.getByRole('button', { name: 'Done' }).click();
  expect(config(origin).cluster.sync.share).toEqual(['epg.sources', 'transcode_profiles']);
  await a.context().close();
  await restart(origin);

  // origin runs the cluster now: Add node, Neighbor makes a code with the roles chosen.
  a = await (await browser.newContext()).newPage();
  await signIn(a, origin);
  wizard = await openWizard(a, origin);
  await wizard.getByRole('radio', { name: /Neighbor/ }).click();
  await expect(wizard.getByRole('radio', { name: /Start a cluster here/ })).toHaveCount(0);
  await wizard.getByRole('button', { name: /^More options/ }).click();
  await wizard.getByRole('switch', { name: 'Allow insecure pairing' }).click();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await expect(wizard.getByRole('checkbox', { name: 'Deliver' })).toBeChecked();
  await shot(wizard, '14-neighbor-share');
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByLabel('Name here').fill('member');
  await wizard.getByRole('button', { name: 'Make code' }).click();
  const code = await wizard.getByRole('textbox', { name: 'Join code' }).inputValue();
  await shot(wizard, '15-neighbor-code');

  // member: join its cluster with the code. The other side refuses plain http until it is allowed here too.
  const join = await openWizard(c, member);
  await join.getByRole('radio', { name: /Neighbor/ }).click();
  await join.getByRole('radio', { name: /Join its cluster with a code/ }).click();
  await join.getByLabel('Join code').fill(code);
  await expect(join.locator('[data-code-kind="cluster"]')).toContainText('as the node "member"');
  await ownAddress(join, member, 'cluster');
  await shot(join, '16-neighbor-join');
  await join.getByRole('button', { name: 'Next' }).click();
  await expect(steps(join)).toHaveText(['1 What is it', '2 Connect', '3 Check']);
  await join.getByRole('button', { name: 'Join cluster' }).click();
  await expect(join.getByRole('alert')).toContainText('plain HTTP');
  await join.getByRole('button', { name: 'Allow insecure pairing' }).click();
  await join.getByRole('switch', { name: 'Allow insecure pairing' }).click();
  await join.getByRole('button', { name: 'Next' }).click();
  await join.getByRole('button', { name: 'Join cluster' }).click();
  await expect(join.getByText('This server joined the cluster')).toBeVisible();
  await expect(join.getByText('Restart gammity')).toBeVisible();
  await shot(join, '17-neighbor-joined');
  expect(config(member).cluster.id).toBe('member');
  expect(config(member).nodes.map((n: { id: string }) => n.id).sort()).toEqual(['member', expect.any(String)].sort());
  await a.context().close();
  await c.context().close();
});

test('a managed server is added with a token test: a wrong token is reported, the right one works and is saved', async ({ browser }) => {
  const origin = servers.origin;
  const studio = servers.studio;
  const page = await (await browser.newContext()).newPage();
  await signIn(page, origin);
  const wizard = await openWizard(page, origin);
  await wizard.getByRole('radio', { name: /Managed/ }).click();
  await expect(wizard.getByRole('button', { name: 'Next' })).toBeDisabled();
  await wizard.getByLabel('Address of its dashboard').fill(studio.base);
  await wizard.getByLabel('API token').fill('gmt_not-a-real-token');
  await shot(wizard, '18-managed-connect');
  await wizard.getByRole('button', { name: 'Next' }).click();
  // The name is generated (an IP address gives no host name to use); the test runs by itself and says the token is refused.
  await expect(wizard.getByLabel('Name', { exact: true })).toHaveAttribute('placeholder', 'server-1');
  const result = wizard.getByRole('status', { name: 'Test result' });
  await expect(result).toContainText('Does not work', { timeout: 20_000 });
  await shot(wizard, '19-managed-test-failed');
  // Back, the right token, and the test passes.
  await wizard.getByRole('button', { name: 'Back' }).click();
  await wizard.getByLabel('API token').fill(studio.token);
  await wizard.getByRole('button', { name: 'Next' }).click();
  await expect(result).toContainText('Works', { timeout: 20_000 });
  await wizard.getByLabel('Name', { exact: true }).fill('Studio');
  await shot(wizard, '20-managed-check');
  await wizard.getByRole('button', { name: 'Save' }).click();
  await expect(wizard.getByText('Saved. studio is in the list.')).toBeVisible();
  await wizard.getByRole('button', { name: 'Done' }).click();
  const row = page.getByRole('list', { name: 'Nodes' }).locator('li[data-node="studio"]');
  await expect(row).toContainText('Managed');
  await expect(row).toContainText('Studio');
  expect(config(origin).nodes.find((n: { id: string }) => n.id === 'studio')).toEqual({ id: 'studio', relation: 'managed', name: 'Studio', url: studio.base, token: studio.token });
  await page.context().close();
});

test('an upstream by hand is tested and written as a node entry with the channels it takes', async ({ browser }) => {
  const studio = servers.studio;
  const page = await (await browser.newContext()).newPage();
  await signIn(page, studio);
  // The other server is not there: its answer is made up, what is checked is what the wizard sends and writes.
  const tested: Record<string, any>[] = []; // eslint-disable-line @typescript-eslint/no-explicit-any
  await page.route('**/api/v1/nodes/test', (route) => {
    tested.push(route.request().postDataJSON());
    return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data: { ok: true, summary: 'Reached the other server and the key is accepted.', latency_ms: 12 }, revision: 'x' }) });
  });
  const wizard = await openWizard(page, studio);
  await wizard.getByRole('radio', { name: /Upstream/ }).click();
  await wizard.getByRole('button', { name: /^More options/ }).click();
  await wizard.getByRole('button', { name: 'Enter the address and key by hand' }).click();
  await expect(wizard.getByRole('button', { name: 'Next' })).toBeDisabled();
  await wizard.getByLabel('Address of the other server').fill('https://origin.example.net:8443');
  await wizard.getByLabel('Name of this server there').fill('edge-1');
  await wizard.getByLabel('Key', { exact: true }).fill('k'.repeat(40));
  await shot(wizard, '21-upstream-by-hand');
  await wizard.getByRole('button', { name: 'Next' }).click();
  // A selection needs something to select by.
  await wizard.getByRole('button', { name: 'A selection' }).click();
  await expect(wizard.getByRole('button', { name: 'Next' })).toBeDisabled();
  await wizard.getByRole('button', { name: 'All', exact: true }).click();
  await wizard.getByRole('switch', { name: 'Preview' }).click();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await expect(wizard.getByRole('status', { name: 'Test result' })).toContainText('Works');
  expect(tested.at(-1)).toMatchObject({ relation: 'upstream', id: 'upstream-1', node: { relation: 'upstream', url: 'https://origin.example.net:8443', peer: 'edge-1' } });
  await wizard.getByLabel('Name here').fill('origin');
  await wizard.getByRole('button', { name: 'Save' }).click();
  await expect(wizard.getByText('Saved. origin is in the list.')).toBeVisible();
  await wizard.getByRole('button', { name: 'Done' }).click();
  expect(config(studio).nodes).toEqual([
    { id: 'origin', relation: 'upstream', url: 'https://origin.example.net:8443', peer: 'edge-1', key: 'k'.repeat(40), take: { streams: 'all' }, mirror: { dvr: 'proxy', preview: false } },
  ]);
  await expect(page.getByRole('list', { name: 'Nodes' }).locator('li[data-node="origin"]')).toContainText('Upstream');
  await page.context().close();
});
