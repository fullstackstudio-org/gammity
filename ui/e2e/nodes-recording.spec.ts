// The Recording section of a neighbor (Nodes plan, task 13) against a real two-node cluster: this spec starts
// two `gammity run` processes (on GAMMITY_E2E_PORT + 100 and up, each with its own config and data directory).
// n0 is the only controller candidate and shares four channels that record; n1 follows it and records them
// too. What is checked is what the page does and what the cluster does with it: n0 sets 5 days and a
// selection for n1, the review names the channels that stop recording there, the policy reaches n1's own
// file, and Reset takes it away. On n1, which is not the controller, the section is read-only. The Add node
// wizard shows its Recording row, the Settings tab offers the cluster-wide fallback with Proxy first, and the
// Nodes list says how long every server has been up. The shared server is not touched.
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
const dir = join(RUN_DIR, 'nodes-recording');
const first = Number(process.env.GAMMITY_E2E_PORT ?? 18080) + 100;
const SECRET = 'e2e-recording-cluster-secret-0123456789abcdef';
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
  dvr: { retention_h: 240, segment_s: 1 },
});
const CHANNELS = ['cam1', 'cam2', 'news1', 'news2'];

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
      streams: i === 0 ? [channel('news1', 'important'), channel('news2', 'important'), channel('cam1', 'cams'), channel('cam2', 'cams')] : [],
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


test('the cluster runs: n0 is the controller, n1 has the shared channels and records them', async () => {
  await expect.poll(async () => (await api(servers.n0, '/cluster/controller'))?.self, { timeout: 60_000 }).toBe(true);
  await expect.poll(() => channelIds(servers.n1), { timeout: 90_000 }).toEqual(CHANNELS);
});

/** The names of the channels that record on a node, from the cluster's table. */
async function recorders(s: Server, node: string): Promise<string[]> {
  const d = await api(s, '/cluster/dvr');
  return ((d?.streams ?? []) as { stream: string; nodes: { node: string; mode: string }[] }[])
    .filter((x) => x.nodes.some((n) => n.node === node && n.mode === 'record'))
    .map((x) => x.stream)
    .sort();
}

/** The state of the recorder of every channel on a server, from its own stream status. */
async function recorderStates(s: Server): Promise<Record<string, string>> {
  const out: Record<string, string> = {};
  for (const id of CHANNELS) out[id] = (await api(s, `/streams/${id}/status`))?.dvr?.state ?? 'none';
  return out;
}

const section = (page: Page) => page.locator('[data-section="recording"]');
/** The whole section with its title, for the screenshots. */
const whole = (page: Page) => page.getByRole('region', { name: 'Recording on this server' });
const policyOf = (s: Server, id: string) => config(s).nodes.find((n: { id: string }) => n.id === id).dvr;

test('5 days and a selection for n1: the review says what stops recording, the policy reaches n1, Reset takes it away', async ({ browser }) => {
  await expect.poll(() => recorders(servers.n0, 'n1'), { timeout: 90_000 }).toEqual(CHANNELS);
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1300 } })).newPage();
  await signIn(page, servers.n0);
  await page.goto(`${servers.n0.base}/#/nodes/n1`);
  await expect(page.getByRole('heading', { name: 'Recording on this server' })).toBeVisible();
  // Nothing written: it records every channel, keeps what each channel asks for, follows the cluster.
  const records = page.getByRole('group', { name: 'What this server records' });
  await expect(records.getByRole('button', { name: 'All', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await expect(page.getByRole('textbox', { name: 'Keep for' })).toHaveAttribute('placeholder', 'Follows each channel');
  await expect(page.getByRole('switch', { name: 'Exchange recordings with other servers' })).toBeChecked();
  const fallback = page.getByRole('group', { name: 'When a recording is not on this server' });
  await expect(fallback.getByRole('button', { name: 'Same as the cluster' })).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('[data-effect="holds"]')).toContainText('4 channels', { timeout: 30_000 });
  await expect(page.locator('[data-effect="oldest"]')).toContainText('back', { timeout: 30_000 });
  await expect(section(page).locator('[data-row="fallback"] .ld-hint').first()).toContainText('fetch it through this server');
  if (shots) await whole(page).screenshot({ path: join(shots, 't13-recording-before.png') });

  // A selection by tag and 5 days, with the live count under it.
  await records.getByRole('button', { name: 'A selection' }).click();
  await page.getByRole('combobox', { name: 'Channels this server records: tags' }).click();
  await page.getByRole('option', { name: 'important', exact: true }).click();
  await expect(page.locator('[data-matches]')).toHaveText('Matches 2 of 4 channels with a recording.');
  await page.getByRole('textbox', { name: 'Keep for' }).fill('5');
  await expect(page.getByRole('region', { name: 'Unsaved changes' })).toContainText('1 unsaved change');
  await section(page).scrollIntoViewIfNeeded();
  if (shots) await whole(page).screenshot({ path: join(shots, 't13-recording-selection.png') });
  const review = await save(page);
  // The review says what stops recording on n1 and what the ceiling does.
  expect(review).toContain('2 channels stop recording on n1: cam1 and cam2');
  expect(review).toContain('at most 5 days');
  expect(policyOf(servers.n0, 'n1')).toEqual({ record: { tags: ['important'] }, retention_h: 120 });

  // The cams stop recording on n1; n0 keeps recording all four. The policy reaches the file of n1 itself.
  await expect.poll(() => recorderStates(servers.n1), { timeout: 60_000 }).toEqual({ cam1: 'disabled', cam2: 'disabled', news1: 'recording', news2: 'recording' });
  expect(await recorderStates(servers.n0)).toEqual({ cam1: 'recording', cam2: 'recording', news1: 'recording', news2: 'recording' });
  await expect.poll(() => policyOf(servers.n1, 'n1'), { timeout: 60_000 }).toEqual({ record: { tags: ['important'] }, retention_h: 120 });
  await expect(page.getByRole('textbox', { name: 'Keep for' })).toHaveValue('5');
  if (shots) await whole(page).screenshot({ path: join(shots, 't13-recording-saved.png') });

  // Everything back to the defaults leaves no policy behind and the cams record on n1 again.
  await records.getByRole('button', { name: 'All', exact: true }).click();
  await page.getByRole('textbox', { name: 'Keep for' }).fill('');
  const back = await save(page);
  expect(back).toContain('2 channels start recording on n1: cam1 and cam2');
  expect(back).toContain('no longer cuts');
  expect(config(servers.n0).nodes.find((n: { id: string }) => n.id === 'n1').dvr).toBeUndefined();
  await expect.poll(() => recorderStates(servers.n1), { timeout: 60_000 }).toEqual({ cam1: 'recording', cam2: 'recording', news1: 'recording', news2: 'recording' });
  await page.context().close();
});

test('a policy with no exchange and its own fallback is written as the page says', async ({ browser }) => {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1300 } })).newPage();
  await signIn(page, servers.n0);
  await page.goto(`${servers.n0.base}/#/nodes/n1`);
  await expect(page.getByRole('heading', { name: 'Recording on this server' })).toBeVisible();
  await page.getByRole('switch', { name: 'Exchange recordings with other servers' }).click();
  await page.getByRole('group', { name: 'When a recording is not on this server' }).getByRole('button', { name: 'Send the viewer there' }).click();
  const review = await save(page);
  expect(review).toContain('stops exchanging recordings with the other servers');
  expect(review).toContain('send the viewer to the server that has it');
  expect(policyOf(servers.n0, 'n1')).toEqual({ storage_sync: false, fallback: 'redirect' });
  // Reset by choosing the defaults again.
  await page.getByRole('switch', { name: 'Exchange recordings with other servers' }).click();
  await page.getByRole('group', { name: 'When a recording is not on this server' }).getByRole('button', { name: 'Same as the cluster' }).click();
  await save(page);
  expect(config(servers.n0).nodes.find((n: { id: string }) => n.id === 'n1').dvr).toBeUndefined();
  await page.context().close();
});

test('on a node that is not the controller the section is read-only and links to the controller', async ({ browser }) => {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1300 } })).newPage();
  await signIn(page, servers.n1);
  await page.goto(`${servers.n1.base}/#/nodes/n0`);
  await expect(page.getByRole('heading', { name: 'Recording on this server' })).toBeVisible();
  const note = section(page).locator('[data-readonly]');
  await expect(note).toContainText('Only the controller changes this');
  await expect(note.getByRole('link', { name: /Open n0, the controller/ })).toHaveAttribute('href', new RegExp(`^${servers.n0.base}/#/nodes/n0$`));
  await expect(page.getByRole('group', { name: 'What this server records' }).getByRole('button', { name: 'None' })).toBeDisabled();
  await expect(page.getByRole('textbox', { name: 'Keep for' })).toBeDisabled();
  await page.context().close();
});

test('the Add node wizard has a Recording row that starts at none, and the review says so', async ({ browser }) => {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1100 } })).newPage();
  await signIn(page, servers.n0);
  await page.goto(`${servers.n0.base}/#/nodes`);
  await page.getByRole('button', { name: 'Add node' }).first().click();
  const wizard = page.getByRole('dialog', { name: 'Add node' });
  await wizard.getByRole('radio', { name: /Neighbor/ }).click();
  await wizard.getByRole('button', { name: /^More options/ }).click();
  await wizard.getByRole('switch', { name: 'Allow insecure pairing' }).click();
  await wizard.getByRole('button', { name: 'Next' }).click();
  const row = wizard.locator('[data-row="recording"]');
  await expect(row).toBeVisible();
  await expect(row.getByRole('button', { name: /^None/ })).toHaveAttribute('aria-pressed', 'true');
  if (shots) await wizard.screenshot({ path: join(shots, 't13-wizard-recording.png') });
  // A selection needs a name before Next.
  await row.getByRole('button', { name: 'A selection' }).click();
  await expect(wizard.getByRole('button', { name: 'Next' })).toBeDisabled();
  await row.getByRole('button', { name: /^None/ }).click();
  await expect(wizard.getByRole('button', { name: 'Next' })).toBeEnabled();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await expect(wizard.locator('[data-sharing-line]', { hasText: 'starts without recording any channel' })).toBeVisible();
  await wizard.getByRole('button', { name: 'Make code' }).click();
  await expect(wizard.getByRole('textbox', { name: 'Join code' })).toBeVisible({ timeout: 20_000 });
  await page.context().close();
});

test('the Settings tab offers the cluster-wide fallback with Proxy first', async ({ browser }) => {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 1100 } })).newPage();
  await signIn(page, servers.n0);
  await page.goto(`${servers.n0.base}/#/nodes/settings`);
  await expect(page.getByRole('heading', { name: 'Recordings' })).toBeVisible();
  const label = page.getByText('When a recording is not here', { exact: true });
  await label.scrollIntoViewIfNeeded();
  await expect(label).toBeVisible();
  const top = (await label.boundingBox())!.y;
  // Proxy first: the three choices stand in this order below the label.
  const ys: number[] = [];
  for (const word of ['Fetch it through this server', 'Send the viewer there', 'Nothing']) {
    const boxes = await page.getByText(word, { exact: true }).evaluateAll((els) => els.map((e) => e.getBoundingClientRect().y));
    const below = boxes.filter((y) => y > top).sort((x, y) => x - y)[0];
    expect(below, word).toBeDefined();
    ys.push(below);
  }
  expect(ys).toEqual([...ys].sort((x, y) => x - y));
  if (shots) await page.screenshot({ path: join(shots, 't13-settings-fallback.png'), fullPage: false });
  await page.context().close();
});

test('the Nodes list says how long every server has been up', async ({ browser }) => {
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 900 } })).newPage();
  await signIn(page, servers.n0);
  await page.goto(`${servers.n0.base}/#/nodes`);
  for (const id of ['n0', 'n1']) await expect(page.locator(`[data-node="${id}"]`)).toContainText(/Up \d+ (s|min|h|d)/, { timeout: 30_000 });
  if (shots) await page.screenshot({ path: join(shots, 't13-nodes-uptime.png') });
  await page.context().close();
});
