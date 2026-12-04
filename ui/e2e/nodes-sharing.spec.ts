// The Sharing section of a neighbor (Nodes plan, task 11) against a real two-node cluster: this spec starts
// two `gammity run` processes (on GAMMITY_E2E_PORT + 80 and up, each with its own config and data directory).
// n0 is the only controller candidate and shares the channels of its config; n1 follows it. What is checked
// is what the page does and what the cluster does with it: n0 narrows n1 to the channels with a tag, the
// others leave n1, and Reset brings them back. On n1, which is not the controller, the section is read-only
// and links to n0. The Add node wizard shows its rows for a new neighbor. The shared server is not touched.
import { expect, test, type Page } from '@playwright/test';
import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { PASSWORD, RUN_DIR } from './helpers';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const bin = join(root, 'target', 'debug', 'gammity');
const fixture = join(root, 'tests', 'fixtures', 'h264_aac_spts.ts');
const dir = join(RUN_DIR, 'nodes-sharing');
const first = Number(process.env.GAMMITY_E2E_PORT ?? 18080) + 80;
const SECRET = 'e2e-sharing-cluster-secret-0123456789abcdef';
/** Saves a screenshot when NODES_SHOTS names a directory (for looking at it; the run does not need it). */
const shots = process.env.NODES_SHOTS;

interface Server {
  id: string;
  base: string;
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

async function stop(s: Server) {
  const c = s.child;
  s.child = null;
  if (!c || c.exitCode !== null) return;
  const exited = new Promise((r) => c.once('exit', r));
  c.kill('SIGTERM');
  await exited;
}

const api = async (s: Server, path: string) => {
  const res = await fetch(`${s.base}/api/v1${path}`, { headers: { authorization: `Bearer ${s.token}` } });
  return ((await res.json()) as { data: any }).data; // eslint-disable-line @typescript-eslint/no-explicit-any
};
/** The ids of the channels a server has. */
const channelIds = async (s: Server): Promise<string[]> => {
  const d = await api(s, '/streams');
  const list = (Array.isArray(d) ? d : (d?.streams ?? d?.items ?? [])) as { id: string }[];
  return list.map((x) => x.id).sort();
};
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const config = (s: Server) => JSON.parse(readFileSync(s.file, 'utf8')) as Record<string, any>;

const channel = (id: string, tag: string) => ({
  id,
  name: id.toUpperCase(),
  tags: [tag],
  inputs: [{ type: 'file', id: 'main', path: fixture, loop: true }],
  outputs: [{ type: 'http_ts', id: 'ts' }],
});
const CHANNELS = ['hd1', 'hd2', 'hd3', 'hd4', 'sd1', 'sd2'];

test.describe.configure({ mode: 'serial', timeout: 180_000 });

test.beforeAll(async () => {
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  if (shots) mkdirSync(shots, { recursive: true });
  const hashed = spawnSync(bin, ['hash-password'], { input: `${PASSWORD}\n`, encoding: 'utf8' });
  const hash = hashed.stdout.trim().split('\n').pop();
  const ports = [0, 1].map((i) => ({ api: first + i * 2, cluster: first + i * 2 + 1 }));
  const members = ['n0', 'n1'].map((id, i) => ({
    id,
    relation: 'neighbor',
    url: `http://127.0.0.1:${ports[i].cluster}`,
    api_url: `http://127.0.0.1:${ports[i].api}`,
    roles: i === 0 ? ['controller', 'ingest'] : ['ingest'],
  }));
  ['n0', 'n1'].forEach((id, i) => {
    const home = join(dir, id);
    mkdirSync(home, { recursive: true });
    const made = spawnSync(bin, ['token', 'create', '--name', `${id}-api`, '--role', 'admin'], { encoding: 'utf8' });
    const text = `${made.stderr}\n${made.stdout}`;
    const token = text.match(/gmt_[0-9a-f]+/)?.[0] ?? '';
    const entry = JSON.parse(text.slice(text.indexOf('{')));
    const file = join(home, 'config.json');
    const body = {
      version: 1,
      settings: { data_dir: join(home, 'data') },
      http: {
        listeners: [
          { bind: `127.0.0.1:${ports[i].api}`, roles: ['api', 'ui', 'play'] },
          { bind: `127.0.0.1:${ports[i].cluster}`, roles: ['cluster'] },
        ],
      },
      ui: { review_changes: true },
      api_tokens: [entry],
      users: [{ name: 'admin', password_hash: hash, role: 'admin' }],
      cluster: { id, secret: SECRET, dead_after_ms: 2000, allow_plaintext: true, sync: { share: ['streams'] } },
      nodes: members,
      streams: i === 0 ? [channel('hd1', 'hd'), channel('hd2', 'hd'), channel('hd3', 'hd'), channel('hd4', 'hd'), channel('sd1', 'sd'), channel('sd2', 'sd')] : [],
    };
    writeFileSync(file, `${JSON.stringify(body, null, 2)}\n`);
    const log = openSync(join(home, 'gammity.log'), 'a');
    const child = spawn(bin, ['run', '-c', file], { cwd: root, stdio: ['ignore', log, log], env: { ...process.env, RUST_LOG: 'info' } });
    servers[id] = { id, base: `http://127.0.0.1:${ports[i].api}`, file, child, token };
  });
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

/** Saves what the bar of the page holds, through the review when it asks; returns the text of the review. */
async function save(page: Page): Promise<string> {
  await page.getByRole('region', { name: 'Unsaved changes' }).getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  let review = '';
  try {
    await dialog.waitFor({ state: 'visible', timeout: 4000 });
    review = (await dialog.innerText()) ?? '';
    await dialog.locator('button.primary').click();
  } catch {
    // Saved without asking.
  }
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toHaveCount(0, { timeout: 20_000 });
  return review;
}

const channelsRow = (page: Page) => page.locator('[data-component="channels"]');

test('the cluster runs: n0 is the controller and n1 has the shared channels', async () => {
  await expect.poll(async () => (await api(servers.n0, '/cluster/controller'))?.self, { timeout: 60_000 }).toBe(true);
  await expect.poll(() => channelIds(servers.n1), { timeout: 90_000 }).toEqual(CHANNELS);
});

test('narrowing n1 to the channels with a tag removes the others from it, and Reset brings them back', async ({ browser }) => {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1100 } })).newPage();
  await signIn(page, servers.n0);
  await page.goto(`${servers.n0.base}/#/nodes/n1`);
  await expect(page.getByRole('heading', { name: 'Sharing' })).toBeVisible();
  await expect(channelsRow(page).locator('[data-value]')).toHaveText('All 6 channels', { timeout: 30_000 });
  await expect(channelsRow(page)).toContainText('From the cluster');
  // The controller edits: the choices are not disabled.
  const choice = page.getByRole('group', { name: 'What this node takes of channels' });
  await expect(choice.getByRole('button', { name: 'Same as the cluster' })).toHaveAttribute('aria-pressed', 'true');
  if (shots) await page.locator('[data-section="sharing"]').screenshot({ path: join(shots, 'sharing-before.png') });

  // Narrow by tag: a selection with the tag `sd`, with the live count under it.
  await choice.getByRole('button', { name: 'A selection' }).click();
  await page.getByRole('combobox', { name: 'Channels this node takes: tags' }).click();
  await page.getByRole('option', { name: 'sd', exact: true }).click();
  await expect(page.locator('[data-matches]')).toHaveText('Matches 2 of 6 channels.');
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toContainText('1 unsaved change');
  if (shots) await page.locator('[data-section="sharing"]').screenshot({ path: join(shots, 'sharing-selection.png') });
  const review = await save(page);
  // The review says what stops running on n1.
  expect(review).toContain('4 channels leave n1');
  expect(config(servers.n0).nodes.find((n: { id: string }) => n.id === 'n1').sync).toEqual({ streams: { tags: ['sd'] } });

  // They leave n1; n0 still has all of them.
  await expect.poll(() => channelIds(servers.n1), { timeout: 60_000 }).toEqual(['sd1', 'sd2']);
  expect(await channelIds(servers.n0)).toEqual(CHANNELS);
  await expect(channelsRow(page).locator('[data-value]')).toHaveText('2 of 6 channels', { timeout: 30_000 });
  await expect(channelsRow(page)).toContainText('Set on this node');
  if (shots) await page.locator('[data-section="sharing"]').screenshot({ path: join(shots, 'sharing-narrowed.png') });

  // Reset: the cluster's value is back and the channels return.
  await channelsRow(page).getByRole('button', { name: 'Reset' }).click();
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toContainText('1 unsaved change');
  const back = await save(page);
  expect(back).toContain('4 channels come to n1');
  expect(config(servers.n0).nodes.find((n: { id: string }) => n.id === 'n1').sync).toBeUndefined();
  await expect.poll(() => channelIds(servers.n1), { timeout: 60_000 }).toEqual(CHANNELS);
  await expect(channelsRow(page).locator('[data-value]')).toHaveText('All 6 channels', { timeout: 30_000 });
  await expect(channelsRow(page)).toContainText('From the cluster');
  await page.context().close();
});

test('on a node that is not the controller the section is read-only and links to the controller', async ({ browser }) => {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1100 } })).newPage();
  await signIn(page, servers.n1);
  await page.goto(`${servers.n1.base}/#/nodes/n0`);
  await expect(page.getByRole('heading', { name: 'Sharing' })).toBeVisible();
  const note = page.locator('[data-section="sharing"] [data-readonly]');
  await expect(note).toContainText('Only the controller changes this');
  await expect(note.getByRole('link', { name: /Open n0, the controller/ })).toHaveAttribute('href', new RegExp(`^${servers.n0.base}/#/nodes/n0$`));
  const choice = page.getByRole('group', { name: 'What this node takes of channels' });
  await expect(choice.getByRole('button', { name: 'None' })).toBeDisabled();
  if (shots) await page.locator('[data-section="sharing"]').screenshot({ path: join(shots, 'sharing-readonly.png') });
  await page.context().close();
});

test('the Add node wizard gives a new neighbor its rows: no channels at first, guide sources and profiles for everyone', async ({ browser }) => {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1000 } })).newPage();
  await signIn(page, servers.n0);
  await page.goto(`${servers.n0.base}/#/nodes`);
  await page.getByRole('button', { name: 'Add node' }).first().click();
  const wizard = page.getByRole('dialog', { name: 'Add node' });
  await wizard.getByRole('radio', { name: /Neighbor/ }).click();
  // The test cluster speaks plain http between the nodes.
  await wizard.getByRole('button', { name: /^More options/ }).click();
  await wizard.getByRole('switch', { name: 'Allow insecure pairing' }).click();
  await wizard.getByRole('button', { name: 'Next' }).click();
  const rows = wizard.locator('[data-section="sharing"]');
  await expect(rows).toBeVisible();
  // Channels start at none; the cluster shares no guide sources or profiles yet, so the suggestion is on.
  await expect(rows.locator('[data-row="channels"]').getByRole('button', { name: /^None/ })).toHaveAttribute('aria-pressed', 'true');
  await expect(rows.getByRole('switch', { name: 'Guide sources' })).toBeChecked();
  await expect(rows.getByRole('switch', { name: 'Transcoding profiles' })).toBeChecked();
  await expect(rows.locator('[data-row="access"]')).toContainText('Same as the cluster');
  if (shots) await wizard.screenshot({ path: join(shots, 'wizard-share.png') });
  await wizard.getByRole('button', { name: 'Next' }).click();
  const lines = wizard.locator('[data-sharing-line]');
  await expect(lines.nth(0)).toContainText('starts without any of the shared channels');
  await expect(lines.nth(1)).toContainText('starts without recording any channel');
  await expect(lines.nth(2)).toContainText('guide sources and the transcoding profiles with every server');
  await wizard.getByRole('button', { name: 'Make code' }).click();
  await expect(wizard.getByRole('textbox', { name: 'Join code' })).toBeVisible({ timeout: 20_000 });
  // The suggestion was written for the cluster, and the code carries a node that takes no channels.
  expect(config(servers.n0).cluster.sync.share).toEqual(expect.arrayContaining(['streams', 'epg.sources', 'transcode_profiles']));
  await page.context().close();
});
