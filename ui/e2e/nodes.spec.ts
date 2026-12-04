// The Nodes list (Nodes plan, task 6): one row per server whatever it is to this one, the mutual link
// as one row, the cluster views as tabs, the old cluster addresses, the banner that converts the
// older spelling through the review dialog, and a read-only list for an observer. The server under
// test has no other nodes, so the answers are mocked (see nodes-mock.ts).
import { expect, test } from '@playwright/test';
import { login } from './helpers';
import { mockCluster } from './cluster-mock';
import { envelope, mockNodes, overview } from './nodes-mock';

/** Saves a screenshot when NODES_SHOTS names a directory (for looking at the pages; the run does not need it). */
const shot = async (page: import('@playwright/test').Page, name: string) => {
  if (process.env.NODES_SHOTS) await page.screenshot({ path: `${process.env.NODES_SHOTS}/${name}.png`, fullPage: true });
};
const rail = (page: import('@playwright/test').Page) => page.getByRole('navigation', { name: 'Main menu' });

test('the list shows every relation, the mutual link as one row, and filters by relation', async ({ page }) => {
  await mockNodes(page);
  await login(page, 'admin');
  // The rail has Nodes, always, and no Cluster or Servers item.
  await expect(rail(page).getByRole('link', { name: 'Nodes', exact: true })).toBeVisible();
  await expect(rail(page).getByRole('link', { name: 'Cluster', exact: true })).toHaveCount(0);
  await expect(rail(page).getByRole('link', { name: 'Servers', exact: true })).toHaveCount(0);
  await rail(page).getByRole('link', { name: 'Nodes', exact: true }).click();
  await expect(page).toHaveURL(/#\/nodes$/);
  await expect(rail(page).getByRole('link', { name: 'Nodes', exact: true })).toHaveAttribute('aria-current', 'page');

  const list = page.getByRole('list', { name: 'Nodes' });
  // This server is the first row; six servers, one of them listed under two relations.
  await expect(list.locator('li.nrow')).toHaveCount(6);
  await expect(list.locator('li.nrow').first()).toHaveAttribute('data-node', 'n1');
  const self = list.locator('li[data-node="n1"]');
  await expect(self).toContainText('This server');
  await expect(self).toContainText('Neighbor');

  const maint = list.locator('li[data-node="n2"]');
  await expect(maint).toContainText('Maintenance: moved 8 of 12');
  await expect(maint).toContainText('Zone ams');

  const up = list.locator('li[data-node="origin"]');
  await expect(up).toContainText('Upstream');
  await expect(up).toContainText('Pulling 12 channels');
  await expect(up).toContainText('https://origin.test:8443');
  await expect(up.getByRole('button', { name: 'Open dashboard' })).toBeVisible();

  const mutual = list.locator('li[data-node="repair"]');
  await expect(mutual.locator('.tag.rel')).toHaveText(['Upstream', 'Downstream']);
  await expect(mutual).toContainText('Key refused');
  await expect(list.locator('li[data-node="edge-1"]')).toContainText('Pulling 2 channels');
  const managed = list.locator('li[data-node="studio"]');
  await expect(managed).toContainText('Managed');
  await expect(managed).toContainText('40 channels, 2 off air');

  // The warning for the refused key is above the list.
  await expect(page.getByRole('list', { name: 'Warnings' })).toContainText('repair: Key refused');

  // The chips filter by relation; a mutual link counts under both.
  const chips = page.getByRole('group', { name: 'Show nodes of a relation' });
  await expect(chips.getByRole('button', { name: /^All/ })).toContainText('6');
  await expect(chips.getByRole('button', { name: /^Downstream/ })).toContainText('2');
  await chips.getByRole('button', { name: /^Downstream/ }).click();
  await expect(list.locator('li.nrow')).toHaveCount(2);
  await expect(list.locator('li[data-node="repair"]')).toBeVisible();
  await chips.getByRole('button', { name: /^All/ }).click();
  await expect(list.locator('li.nrow')).toHaveCount(6);

  await shot(page, 'nodes-list');
});

test('with a cluster the cluster views are tabs under Nodes', async ({ page }) => {
  await mockCluster(page);
  await login(page, 'admin');
  await page.goto('/#/nodes');
  const tabs = page.getByRole('navigation', { name: 'Nodes sections' });
  await expect(tabs.getByRole('link')).toHaveText(['Nodes', 'Topology', 'Jobs', 'Archives', 'Balancer', 'Shared configuration', 'Settings']);
  await expect(tabs.getByRole('link', { name: 'Nodes' })).toHaveAttribute('aria-current', 'page');
  await tabs.getByRole('link', { name: 'Jobs' }).click();
  await expect(page).toHaveURL(/#\/nodes\/jobs$/);
  await expect(tabs.getByRole('link', { name: 'Jobs' })).toHaveAttribute('aria-current', 'page');
  await expect(page.getByRole('heading', { name: 'Nodes', level: 1 })).toBeVisible();
  await expect(rail(page).getByRole('link', { name: 'Nodes', exact: true })).toHaveAttribute('aria-current', 'page');
  await shot(page, 'nodes-jobs-tab');
});

test('the old cluster addresses land on the matching Nodes view; the old pages stay reachable', async ({ page }) => {
  await mockCluster(page);
  await login(page, 'admin');
  for (const [old, now, tab] of [
    ['topology', 'topology', 'Topology'],
    ['jobs', 'jobs', 'Jobs'],
    ['dvr', 'dvr', 'Archives'],
    ['balancer', 'balancer', 'Balancer'],
    ['shared', 'shared', 'Shared configuration'],
    ['settings', 'settings', 'Settings'],
  ]) {
    await page.goto(`/#/cluster/${old}`);
    await expect(page).toHaveURL(new RegExp(`#/nodes/${now}$`));
    await expect(page.getByRole('navigation', { name: 'Nodes sections' }).getByRole('link', { name: tab, exact: true })).toHaveAttribute('aria-current', 'page');
  }
  // Until the old pages are removed they answer on their own addresses and light the Nodes item.
  await page.goto('/#/cluster/nodes');
  await expect(page).toHaveURL(/#\/cluster\/nodes$/);
  await expect(page.getByRole('table', { name: 'Cluster nodes' })).toBeVisible();
  await expect(rail(page).getByRole('link', { name: 'Nodes', exact: true })).toHaveAttribute('aria-current', 'page');
  await page.goto('/#/cluster/link');
  await expect(page).toHaveURL(/#\/cluster\/link$/);
  await page.goto('/#/servers');
  await expect(page.getByRole('heading', { name: 'All servers' })).toBeVisible();
});

test('the banner converts the older spelling through the review dialog', async ({ page }) => {
  const legacy = { peers: 1, upstreams: 1, mirrors: 0, cluster_nodes: 0, servers: 1 };
  const mock = await mockNodes(page, overview({ legacy }));
  const preview = {
    preview: true,
    lossless: true,
    moved: { upstreams: 1, downstreams: 1, neighbors: 0, managed: 1, manage: 0, takes: 0 },
    notes: [{ path: 'link.mirrors[all]', message: 'A rule that is not an upstream\'s own stays where it is.' }],
    changes: [
      { path: 'link.upstreams', before: [{ id: 'origin', url: 'https://origin.test:8443', key: '***' }] },
      { path: 'nodes', after: [{ relation: 'upstream', id: 'origin', url: 'https://origin.test:8443', key: '***' }] },
    ],
  };
  await page.route('**/api/v1/nodes/convert**', (route) => {
    const req = route.request();
    const url = new URL(req.url());
    mock.posts.push({ path: url.pathname + url.search, ifMatch: req.headers()['if-match'], body: req.postDataJSON() });
    if (url.searchParams.get('preview') === '1') return route.fulfill(envelope(preview));
    mock.push(overview());
    return route.fulfill(envelope({ ...preview, preview: false, changes: undefined }, 'rev-2'));
  });
  await login(page, 'admin');
  await page.goto('/#/nodes');
  const banner = page.getByRole('status').filter({ hasText: 'written the older way' });
  await expect(banner).toContainText('3 servers are written the older way.');
  await banner.getByRole('button', { name: 'Convert' }).click();

  // Nothing is written until the review is confirmed.
  const dialog = page.getByRole('dialog');
  await expect(dialog).toContainText('Convert to nodes');
  await expect(dialog).toContainText('Moves 1 upstream, 1 downstream, 1 managed server');
  await expect(dialog).toContainText('link.mirrors[all]');
  expect(mock.posts.map((p) => p.path)).toEqual(['/api/v1/nodes/convert?preview=1']);
  await shot(page, 'nodes-convert-review');
  await dialog.getByRole('button', { name: 'Convert', exact: true }).click();

  await expect.poll(() => mock.posts.map((p) => p.path)).toEqual(['/api/v1/nodes/convert?preview=1', '/api/v1/nodes/convert']);
  expect(mock.posts[1].ifMatch).toBeTruthy();
  await expect(banner).toHaveCount(0);
  await expect(page.getByText('Converted.')).toBeVisible();
});

test('an observer sees the list and can change nothing', async ({ page }) => {
  await mockNodes(page, overview({ legacy: { peers: 1, upstreams: 0, mirrors: 0, cluster_nodes: 0, servers: 0 } }));
  await login(page, 'observer');
  await page.goto('/#/nodes');
  const list = page.getByRole('list', { name: 'Nodes' });
  await expect(list.locator('li.nrow')).toHaveCount(6);
  await expect(page.getByRole('button', { name: 'Add node' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Convert' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: /^More actions/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Maintenance', exact: true })).toHaveCount(0);
  await expect(page.getByText('Your role can look at the nodes, not change them.')).toBeVisible();
});

test('without any other server the list says what nodes are and offers Add node', async ({ page }) => {
  await mockNodes(page, overview({ nodes: [] }));
  await login(page, 'admin');
  await page.goto('/#/nodes');
  await expect(page.getByText('No other servers yet.')).toBeVisible();
  await page.getByRole('button', { name: 'Add node' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('radio')).toHaveCount(4);
  await expect(dialog.getByRole('radio', { name: /Neighbor/ })).toBeVisible();
  await shot(page, 'nodes-empty');
});

test('a row menu rotates a key at once, and turns off or removes an entry through the review dialog', async ({ page }) => {
  const state = overview();
  state.nodes = state.nodes.map((n: { id: string; spelling: string }) => (n.id === 'origin' ? { ...n, spelling: 'link.upstreams' } : n));
  const mock = await mockNodes(page, state);
  const puts: { ifMatch: string | undefined; body: Record<string, any> }[] = []; // eslint-disable-line @typescript-eslint/no-explicit-any
  await page.route('**/api/v1/config', async (route) => {
    const req = route.request();
    if (req.method() === 'PUT') {
      puts.push({ ifMatch: req.headers()['if-match'], body: req.postDataJSON() });
      return route.fulfill(envelope({ revision: 'rev-2' }, 'rev-2'));
    }
    const response = await route.fetch();
    const json = await response.json();
    json.data.config.link = { ...(json.data.config.link ?? {}), upstreams: [{ id: 'origin', url: 'https://origin.test:8443', key: '***' }, { id: 'other', url: 'https://other.test:8443', key: '***' }] };
    return route.fulfill({ response, json });
  });
  await page.route('**/api/v1/config/plan', (route) =>
    route.fulfill(envelope({ base_revision: 'rev-1', severity: 'none', summary: 'No stream restarts.', items: [], validation: { valid: true, problems: [] } })),
  );
  await page.route('**/api/v1/nodes/origin/rotate**', (route) => {
    mock.posts.push({ path: new URL(route.request().url()).pathname + new URL(route.request().url()).search, ifMatch: undefined, body: null });
    return route.fulfill(envelope({ id: 'origin', relation: 'upstream', rotating: true }));
  });
  await login(page, 'admin');
  await page.goto('/#/nodes');
  const row = page.locator('li[data-node="origin"]');

  await row.getByRole('button', { name: 'More actions for origin' }).click();
  await row.getByRole('menuitem', { name: 'Rotate key' }).click();
  await expect.poll(() => mock.posts.map((p) => p.path)).toEqual(['/api/v1/nodes/origin/rotate?relation=upstream']);

  // Turning off shows the change first and writes it with the revision it was read at.
  await row.getByRole('button', { name: 'More actions for origin' }).click();
  await row.getByRole('menuitem', { name: 'Turn off' }).click();
  const review = page.getByRole('dialog').filter({ hasText: 'Turn off upstream origin' });
  await expect(review).toContainText('"enabled": false');
  expect(puts).toHaveLength(0);
  await review.getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => puts.length).toBe(1);
  expect(puts[0].ifMatch).toBeTruthy();
  expect(puts[0].body.link.upstreams).toEqual([{ id: 'origin', url: 'https://origin.test:8443', key: '***', enabled: false }, { id: 'other', url: 'https://other.test:8443', key: '***' }]);

  // Removing asks first, then reviews, then writes the list without the entry.
  await row.getByRole('button', { name: 'More actions for origin' }).click();
  await row.getByRole('menuitem', { name: 'Remove' }).click();
  await page.getByRole('dialog').filter({ hasText: 'Remove origin?' }).getByRole('button', { name: 'Review the removal' }).click();
  const removal = page.getByRole('dialog').filter({ hasText: 'Remove upstream origin' });
  await removal.getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => puts.length).toBe(2);
  expect(puts[1].body.link.upstreams).toEqual([{ id: 'other', url: 'https://other.test:8443', key: '***' }]);
});
