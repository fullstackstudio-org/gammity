// Pairing and secret rotation in the dashboard (task 18.6, "no hand-made secrets"), against the
// real dashboard server with the pairing endpoints answered here: the server under test is a
// single node without a cluster or link peers. What is checked is what the dashboard sends and
// shows: a code is shown once with its expiry and fingerprint, a joined server is told to restart,
// the rotation panel follows the phases, and a secret is made by the server, never by hand.
import { createHash } from 'node:crypto';
import { expect, test, type Page } from '@playwright/test';
import { login } from './helpers';
import { envelope, failure, mockCluster, type Obj } from './cluster-mock';
import { linkConfig, mockLink, overview } from './link-mock';

const dialog = (page: Page, name: string | RegExp) => page.getByRole('dialog', { name });

/** What the page POSTed to the pairing endpoints (path, body). */
interface Posts {
  list: { method: string; path: string; body: Obj | null }[];
}

const FINGERPRINT = 'AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99';

/** A join code the way the server encodes it (crates/gammity-api/src/pairing/code.rs), so the dashboard can read its kind. */
function realCode(kind: 'cluster' | 'link', target: string, url = 'https://a.example.com:8443'): string {
  const exp = Buffer.alloc(8);
  exp.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 1000) + 3600));
  const text = (t: string) => Buffer.concat([Buffer.from([Buffer.byteLength(t)]), Buffer.from(t)]);
  const body = Buffer.concat([Buffer.from([1, kind === 'cluster' ? 1 : 2, 0]), Buffer.alloc(8, 1), Buffer.alloc(20, 2), exp, text(target), text(url)]);
  return `gmj1-${Buffer.concat([body, createHash('sha256').update(body).digest().subarray(0, 4)]).toString('base64url')}`;
}

function code(kind: 'cluster' | 'link', target: string): Obj {
  return { code: `gmj1.${kind}.${target}.SECRETPART`, id: `${kind}-code-1`, kind, target, expires_ms: Date.now() + 900_000, url: 'https://this.example.com:8443', fingerprint: FINGERPRINT };
}

/** The pairing endpoints; registered after the other mocks, so these answer first. */
async function mockPairing(page: Page, rows: Obj[] = []): Promise<Posts & { rows: Obj[] }> {
  const posts: Posts & { rows: Obj[] } = { list: [], rows };
  const record = (route: import('@playwright/test').Route) => {
    const r = route.request();
    posts.list.push({ method: r.method(), path: new URL(r.url()).pathname, body: r.postData() ? r.postDataJSON() : null });
  };
  await page.route('**/api/v1/pairing/codes', (route) => route.fulfill(envelope(posts.rows)));
  await page.route('**/api/v1/pairing/codes/*', (route) => {
    record(route);
    posts.rows = posts.rows.map((x) => (route.request().url().endsWith(String(x.id)) ? { ...x, state: 'revoked', closed_ms: Date.now() } : x));
    return route.fulfill(envelope({}));
  });
  await page.route('**/api/v1/cluster/join-codes', (route) => {
    record(route);
    const made = code('cluster', String((route.request().postDataJSON() as Obj).node_id));
    posts.rows = [{ id: made.id, kind: 'cluster', target: made.target, state: 'pending', created_ms: Date.now(), expires_ms: made.expires_ms, created_by: 'admin', closed_ms: null, note: null, insecure: false }, ...posts.rows];
    return route.fulfill(envelope(made));
  });
  await page.route('**/api/v1/link/join-codes', (route) => {
    record(route);
    const made = code('link', String((route.request().postDataJSON() as Obj).peer_id));
    posts.rows = [{ id: made.id, kind: 'link', target: made.target, state: 'pending', created_ms: Date.now(), expires_ms: made.expires_ms, created_by: 'admin', closed_ms: null, note: null, insecure: false }, ...posts.rows];
    return route.fulfill(envelope(made));
  });
  return posts;
}

test('a secret field makes its value with the server: Generate fills it, shown with a copy hint, never typed', async ({ page }) => {
  await login(page, 'admin');
  const asked: unknown[] = [];
  await page.route('**/api/v1/secrets/generate', (route) => {
    asked.push(route.request().postDataJSON());
    return route.fulfill(envelope({ secret: 'generated-secret-value-0123456789abcdef' }));
  });
  await page.goto('/#/settings/access');
  await page.getByRole('region', { name: 'Playback access' }).locator('button[aria-expanded]').filter({ hasText: /More options/ }).click();
  await page.getByRole('button', { name: 'Add backend' }).click();
  const card = page.getByRole('region', { name: 'backend 1' });
  await card.getByRole('button', { name: 'Add header' }).click();
  // An empty secret offers Generate first.
  const generate = card.getByRole('button', { name: /^Generate/ });
  await expect(generate).toHaveClass(/primary/);
  await generate.click();
  await expect(card.locator('input[type="text"][aria-invalid]').last()).toHaveValue('generated-secret-value-0123456789abcdef');
  await expect(card.getByRole('status')).toContainText('shown this once');
  expect(asked).toEqual([{ format: 'token' }]);
  // An error from the server is shown and fills nothing.
  await page.route('**/api/v1/secrets/generate', (route) => route.fulfill(failure(500, 'internal', 'no random source')));
  await card.getByRole('button', { name: /^Generate/ }).click();
  await expect(page.getByText('Could not generate a secret: no random source')).toBeVisible();
});

test('add a node: a code with the id, roles and expiry that were chosen, shown once with its fingerprint; the list can revoke it', async ({ page }) => {
  await mockCluster(page);
  const mock = await mockPairing(page);
  await login(page, 'admin');
  await page.goto('/#/cluster/nodes');
  await page.getByRole('button', { name: 'Add node' }).click();
  const add = dialog(page, 'Add a node');
  // The id starts from the free numbered id; Deliver is the default role.
  await expect(add.getByLabel('Node id')).toHaveValue('node-1');
  await expect(add.getByRole('checkbox', { name: 'Deliver' })).toBeChecked();
  await add.getByRole('checkbox', { name: 'Balancer' }).check();
  await add.getByLabel('Zone').fill('ams');
  await add.getByLabel('Code is valid for').selectOption('3600');
  // The insecure option hides under Advanced, with its warning.
  await add.getByRole('button', { name: /^Advanced/ }).click();
  await expect(add.getByRole('note')).toContainText('Only for a network you fully control');
  await add.getByRole('button', { name: 'Make join code' }).click();

  expect(mock.list.map((p) => p.path)).toContain('/api/v1/cluster/join-codes');
  expect(mock.list.find((p) => p.path.endsWith('/cluster/join-codes'))?.body).toEqual({ node_id: 'node-1', roles: ['deliver', 'balancer'], zone: 'ams', expires_in_s: 3600 });
  const shown = dialog(page, 'Join code for the new node');
  await expect(shown.getByRole('textbox', { name: 'Join code' })).toHaveValue('gmj1.cluster.node-1.SECRETPART');
  await expect(shown.getByRole('textbox', { name: 'Certificate fingerprint' })).toHaveValue(FINGERPRINT);
  await expect(shown.getByRole('timer')).toContainText(/Valid for 1[45] min/);
  await shown.getByRole('button', { name: 'I have copied it' }).click();

  // The list of codes shows the waiting one (never the code itself) and revokes it.
  const row = page.locator('tr[data-code="cluster-code-1"]');
  await expect(row).toContainText('node-1');
  await expect(row).toContainText('Waiting');
  await expect(page.getByText('SECRETPART')).toHaveCount(0);
  await row.getByRole('button', { name: 'Revoke' }).click();
  await row.locator('[data-confirm-action]').click();
  await expect(row).toContainText('Revoked');
  expect(mock.list.some((p) => p.method === 'DELETE' && p.path.endsWith('/pairing/codes/cluster-code-1'))).toBe(true);
});

test('join a cluster: the code and this server\'s address go to the server, then it says to restart', async ({ page }) => {
  await login(page, 'admin');
  const mock = await mockPairing(page);
  const joins: Obj[] = [];
  await page.route('**/api/v1/cluster/join', (route) => {
    joins.push(route.request().postDataJSON());
    if (joins.length === 1) return route.fulfill(failure(409, 'bad_code', 'This join code is not valid.'));
    return route.fulfill(envelope({ node_id: 'node-3', nodes: [{ id: 'n1' }, { id: 'node-3' }], restart_required: true }));
  });
  const joinCode = realCode('cluster', 'node-3');
  await page.goto('/#/cluster/nodes');
  await page.getByRole('button', { name: 'Connect with a code' }).click();
  const join = dialog(page, 'Connect with a code');
  // Pasting the code says what it will do, and only the fields of that kind show.
  await join.getByLabel('Join code', { exact: true }).fill('hello');
  await expect(join.getByRole('alert')).toContainText('starts with gmj1-');
  await join.getByLabel('Join code', { exact: true }).fill(joinCode);
  await expect(join.locator('[data-code-kind="cluster"]')).toContainText('joins the cluster at https://a.example.com:8443 as the node "node-3"');
  await expect(join.getByLabel('Name of the other server')).toHaveCount(0);
  // The address starts from the dashboard's own address and the port of its listener.
  await expect(join.getByLabel('Reachable for the other server at')).toHaveValue(/^http:\/\/127\.0\.0\.1:\d+$/);
  await join.getByLabel('Reachable for the other server at').selectOption({ label: 'Other address…' });
  await join.getByLabel('Other address').fill('https://node3.example.com:8443');
  await join.getByRole('button', { name: 'Join cluster' }).click();
  // A refusal shows the server's own message.
  await expect(join.getByRole('alert')).toContainText('This join code is not valid.');
  await join.getByRole('button', { name: 'Join cluster' }).click();
  const result = join.getByRole('status', { name: 'Join result' });
  await expect(result).toContainText('joined the cluster as node-3');
  await expect(result).toContainText('Restart gammity');
  expect(joins).toEqual([
    { code: joinCode, url: 'https://node3.example.com:8443' },
    { code: joinCode, url: 'https://node3.example.com:8443' },
  ]);
  expect(mock.list).toEqual([]);
});

function rotationView(phase: string | null, extra: Obj = {}): Obj {
  const rotation =
    phase === null
      ? null
      : {
          id: 'rot-1',
          hash: 'abc',
          phase,
          started_ms: Date.now() - 30_000,
          phase_started_ms: Date.now() - 10_000,
          started_by: 'admin',
          nodes: {
            n1: { state: 'done', attempts: 1, at_ms: Date.now() - 5000 },
            n2: { state: 'done', attempts: 1, at_ms: Date.now() - 4000 },
            n3: { state: 'failed', attempts: 4, error: 'connection refused' },
          },
          skipped: [],
        };
  return { rotation, can_start: phase === null, blocked: null, can_force: false, can_abort: phase === 'accept', local: phase === null ? 'single' : 'accepting', ...extra };
}

test('secret rotation: start with a confirmation, follow the phases by polling, skip an unconfirmed node, abort', async ({ page }) => {
  await mockCluster(page);
  const state: { view: Obj } = { view: rotationView(null) };
  const calls: string[] = [];
  await page.route(/\/api\/v1\/cluster\/secret\/rotat/, (route) => {
    const r = route.request();
    const path = new URL(r.url()).pathname.replace('/api/v1', '');
    if (r.method() !== 'GET') calls.push(`${r.method()} ${path}`);
    if (r.method() === 'POST' && path === '/cluster/secret/rotate') state.view = rotationView('accept');
    if (r.method() === 'POST' && path === '/cluster/secret/rotation/force') state.view = rotationView('sign', { can_force: false });
    if (r.method() === 'DELETE') state.view = rotationView('aborted', { can_abort: false });
    return route.fulfill(envelope(state.view));
  });
  await login(page, 'admin');
  await page.goto('/#/cluster/settings');
  const panel = page.getByRole('region', { name: 'Secret rotation' });
  await expect(panel).toContainText('This node uses one secret.');
  await expect(panel).toContainText('No rotation has run.');

  // Starting asks first and says it runs by itself on every node.
  await panel.getByRole('button', { name: 'Start rotation' }).click();
  const ask = dialog(page, 'Rotate the cluster secret?');
  await expect(ask).toContainText('every node by itself');
  expect(calls).toEqual([]);
  await ask.getByRole('button', { name: 'Start rotation' }).click();
  await expect(panel.locator('li[data-step="accept"]')).toHaveAttribute('data-state', 'current');
  await expect(panel.locator('li[data-step="sign"]')).toHaveAttribute('data-state', 'todo');
  expect(calls).toEqual(['POST /cluster/secret/rotate']);

  // Per node: confirmed, failed with its error.
  const nodes = panel.getByRole('table', { name: 'Rotation per node' });
  await expect(nodes.locator('tr[data-node="n1"]')).toContainText('Done');
  await expect(nodes.locator('tr[data-node="n3"]')).toContainText('Failed, retrying');
  await expect(nodes.locator('tr[data-node="n3"]')).toContainText('connection refused');

  // The panel polls: the next phase appears without a click, and Skip is offered once the server allows it.
  state.view = rotationView('sign', { can_force: true, can_abort: false });
  await expect(panel.locator('li[data-step="sign"]')).toHaveAttribute('data-state', 'current', { timeout: 6000 });
  await expect(panel.locator('li[data-step="accept"]')).toHaveAttribute('data-state', 'done');
  await panel.getByRole('button', { name: 'Skip unconfirmed nodes' }).click();
  await expect(dialog(page, 'Skip the nodes that have not confirmed?')).toContainText('keeps the old secret');
  await dialog(page, 'Skip the nodes that have not confirmed?').getByRole('button', { name: 'Skip those nodes' }).click();
  await expect.poll(() => calls).toContain('POST /cluster/secret/rotation/force');

  // Aborting is offered in the accept phase only.
  state.view = rotationView('accept');
  await expect(panel.getByRole('button', { name: 'Abort rotation' })).toBeVisible({ timeout: 6000 });
  await panel.getByRole('button', { name: 'Abort rotation' }).click();
  await dialog(page, 'Abort the rotation?').getByRole('button', { name: 'Abort rotation' }).click();
  await expect.poll(() => calls).toContain('DELETE /cluster/secret/rotation');
  await expect(panel).toContainText('Stopped');
});

test('a rotation that cannot start says why', async ({ page }) => {
  await mockCluster(page);
  await page.route('**/api/v1/cluster/secret/rotation', (route) =>
    route.fulfill(envelope({ rotation: null, can_start: false, blocked: 'Node n3 is down. Start again when every node is up.', can_force: false, can_abort: false, local: 'single' })),
  );
  await login(page, 'admin');
  await page.goto('/#/cluster/settings');
  const panel = page.getByRole('region', { name: 'Secret rotation' });
  await expect(panel).toContainText('Node n3 is down');
  await expect(panel.getByRole('button', { name: 'Start rotation' })).toBeDisabled();
});

test('a node with leftover secrets offers a reset; a non-controller names the controller; the advice on leaks is shown', async ({ page }) => {
  await mockCluster(page);
  const state: { view: Obj } = {
    view: {
      rotation: null,
      can_start: false,
      blocked: 'rotations are started on the controller (n1), so two never run at once',
      can_force: false,
      can_abort: false,
      local: 'accepting',
      can_reset: true,
      controller: 'n1',
    },
  };
  const calls: string[] = [];
  await page.route(/\/api\/v1\/cluster\/secret\/rotat/, (route) => {
    const r = route.request();
    const path = new URL(r.url()).pathname.replace('/api/v1', '');
    if (r.method() !== 'GET') calls.push(`${r.method()} ${path}`);
    if (r.method() === 'POST' && path === '/cluster/secret/rotation/reset') state.view = { ...state.view, can_reset: false, local: 'single' };
    return route.fulfill(envelope(state.view));
  });
  await login(page, 'admin');
  await page.goto('/#/cluster/settings');
  const panel = page.getByRole('region', { name: 'Secret rotation' });
  await expect(panel).toContainText('started on the controller (n1)');
  await expect(panel.getByRole('button', { name: 'Start rotation' })).toBeDisabled();
  await expect(panel).toContainText('not a cure for a leak');
  await panel.getByRole('button', { name: 'Reset this node' }).click();
  const ask = dialog(page, 'Reset the secrets of this node?');
  await expect(ask).toContainText('Only do this when no rotation runs anywhere');
  await ask.getByRole('button', { name: 'Reset this node' }).click();
  await expect.poll(() => calls).toEqual(['POST /cluster/secret/rotation/reset']);
  await expect(panel.getByRole('button', { name: 'Reset this node' })).toHaveCount(0);
});

test('add a peer: a code for another server with the chosen address, id and share; shown once and listed', async ({ page }) => {
  await mockLink(page, { link: { id: 'origin', peers: [{ id: 'edge-1', key: '***' }] } });
  const mock = await mockPairing(page);
  // Only a loopback interface, whatever machine the test runs on.
  await page.route('**/api/v1/system/interfaces', (route) => route.fulfill(envelope({ interfaces: [{ name: 'lo', ipv4: ['127.0.0.1'], loopback: true, up: true }] })));
  await login(page, 'admin');
  await page.goto('/#/cluster/link');
  await page.getByRole('button', { name: 'Add a peer' }).click();
  const add = dialog(page, 'Add a peer');
  // The address starts from the dashboard's own address and the port of its listener.
  await expect(add.getByLabel('Reachable for the other server at')).toHaveValue(/^http:\/\/127\.0\.0\.1:\d+$/);
  await expect(add.getByLabel('Name', { exact: true })).toHaveValue('peer-1');
  // Only loopback is available here, so the dialog warns that the other server cannot reach it.
  await expect(add.getByText('The other server cannot reach localhost')).toBeVisible();
  await add.getByLabel('Reachable for the other server at').selectOption({ label: 'Custom…' });
  await add.getByLabel('Other address').fill('https://this.example.com:8443');
  await expect(add.getByText('The other server cannot reach localhost')).toHaveCount(0);
  await add.getByLabel('Name', { exact: true }).fill('edge-2');
  await add.getByRole('radio', { name: /^All streams/ }).check();
  // What it may read and how long the code lives are under More options.
  await add.getByRole('button', { name: /^More options/ }).click();
  await add.getByRole('button', { name: 'Custom', exact: true }).click();
  await add.getByRole('switch', { name: 'Archive copy' }).click();
  await add.getByRole('button', { name: '1 day' }).click();
  await add.getByRole('button', { name: 'Create' }).click();

  const body = mock.list.find((p) => p.path.endsWith('/link/join-codes'))?.body as Obj;
  expect(body.url).toBe('https://this.example.com:8443');
  expect(body.peer_id).toBe('edge-2');
  expect(body.streams).toBe('all');
  expect(body.expires_in_s).toBe(86400);
  expect(body.share).toEqual(['ts', 'meta', 'epg', 'preview', 'dvr', 'dvr_mirror']);
  expect(body.allow_insecure).toBeUndefined();

  const shown = dialog(page, 'Join code for the other server');
  await expect(shown.getByRole('textbox', { name: 'Join code' })).toHaveValue('gmj1.link.edge-2.SECRETPART');
  await expect(shown.getByRole('textbox', { name: 'Certificate fingerprint' })).toHaveValue(FINGERPRINT);
  await shown.getByRole('button', { name: 'I have copied it' }).click();
  await expect(page.locator('tr[data-code="link-code-1"]')).toContainText('Waiting');
});

test('join with a code: the upstream is added; rotating a key asks first and the rotating state shows', async ({ page }) => {
  const rotating = overview();
  const peers = (rotating.peers as Obj[]).map((p) => ({ ...p }));
  const ups = (rotating.upstreams as Obj[]).map((u, i) => (i === 0 ? { ...u, pinned: true } : u));
  const mock = await mockLink(page, { link: linkConfig(), overview: { ...rotating, peers, upstreams: ups } });
  await mockPairing(page);
  const calls: { path: string; body: Obj | null }[] = [];
  await page.route('**/api/v1/link/join', (route) => {
    calls.push({ path: 'join', body: route.request().postDataJSON() });
    return route.fulfill(envelope({ upstream_id: 'hq-2', peer_id: 'edge-9', publisher: 'hq-2', pinned: true }));
  });
  await page.route('**/api/v1/link/*/*/rotate', (route) => {
    calls.push({ path: new URL(route.request().url()).pathname.replace('/api/v1', ''), body: null });
    return route.fulfill(envelope({ peer: { id: 'edge-1' }, rotating: true }));
  });
  await login(page, 'admin');
  await page.goto('/#/cluster/link');

  // A pinned upstream says so.
  await expect(page.locator('tr[data-upstream="hq"]').locator('[data-pinned]')).toHaveText('Pinned certificate');

  await page.getByRole('button', { name: 'Connect with a code' }).click();
  const join = dialog(page, 'Connect with a code');
  const linkCode = realCode('link', 'edge-9');
  await join.getByLabel('Join code', { exact: true }).fill(linkCode);
  await expect(join.locator('[data-code-kind="link"]')).toContainText('read streams from https://a.example.com:8443');
  await expect(join.getByLabel('Reachable for the other server at')).toHaveCount(0);
  await join.getByLabel(/^Name of the other server/).fill('hq-2');
  await join.getByRole('button', { name: 'Connect', exact: true }).click();
  await expect(join.getByRole('status')).toContainText('Connected.');
  await expect(join.getByRole('status')).toContainText('hq-2');
  expect(calls).toEqual([{ path: 'join', body: { code: linkCode, upstream_id: 'hq-2' } }]);
  await join.getByRole('button', { name: 'Done' }).click();

  // Rotating a key asks first.
  calls.length = 0;
  const peer = page.locator('tr[data-peer="edge-1"]');
  await peer.getByRole('button', { name: 'Rotate key' }).click();
  await expect(peer.getByText('Rotate the key of edge-1?')).toBeVisible();
  expect(calls).toEqual([]);
  await peer.locator('[data-confirm-action]').click();
  await expect.poll(() => calls.map((c) => c.path)).toEqual(['/link/peers/edge-1/rotate']);

  // The overview says it is rotating: a badge on the peer and on the upstream, and no second rotation.
  mock.push({ ...mock.overview, peers: peers.map((p) => ({ ...p, rotating: true })), upstreams: ups.map((u) => ({ ...u, rotating: u.id === 'hq' })) });
  await expect(peer.locator('[data-rotating]')).toHaveText('Rotating');
  await expect(peer.getByRole('button', { name: 'Rotate key' })).toBeDisabled();
  await expect(page.locator('tr[data-upstream="hq"]').locator('[data-rotating]')).toHaveText('Rotating');
  await expect(page.locator('tr[data-upstream="dr"]').locator('[data-rotating]')).toHaveCount(0);
  await page.locator('tr[data-upstream="dr"]').getByRole('button', { name: 'Rotate key' }).click();
  await page.locator('tr[data-upstream="dr"]').locator('[data-confirm-action]').click();
  await expect.poll(() => calls.map((c) => c.path)).toContain('/link/upstreams/dr/rotate');
});

test('create an API token: made by the server with the revision of the config, shown once', async ({ page }) => {
  await login(page, 'admin');
  const sent: Obj[] = [];
  await page.route('**/api/v1/tokens', (route) => {
    if (route.request().method() !== 'POST') return route.fallback();
    sent.push(route.request().postDataJSON());
    return route.fulfill(envelope({ name: 'ci', role: 'observer', token: 'gmt_0123456789abcdef0123456789abcdef' }));
  });
  await page.goto('/#/settings/access');
  await page.getByRole('button', { name: 'Create token' }).click();
  const make = dialog(page, 'Create an API token');
  await expect(make.getByLabel('Name')).toHaveValue('token-1');
  await make.getByLabel('Name').fill('ci');
  await make.getByLabel('Role').selectOption('observer');
  await make.getByRole('button', { name: 'Create token' }).click();

  const shown = dialog(page, 'Your new token');
  await expect(shown.getByRole('textbox', { name: 'API token' })).toHaveValue('gmt_0123456789abcdef0123456789abcdef');
  await expect(shown).toContainText('Shown this once');
  expect(sent).toHaveLength(1);
  expect(sent[0]).toMatchObject({ name: 'ci', role: 'observer' });
  expect(typeof sent[0].revision).toBe('string');
  expect(String(sent[0].revision).length).toBeGreaterThan(0);
  await shown.getByRole('button', { name: 'I have copied it' }).click();

  // Opening the dialog again starts a new token; the old one is gone.
  await page.getByRole('button', { name: 'Create token' }).click();
  await expect(page.getByRole('textbox', { name: 'API token' })).toHaveCount(0);
});
