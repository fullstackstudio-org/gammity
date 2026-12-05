// The cluster-wide stream list on the Streams page, against the real dashboard server with the
// cluster answers mocked (the server under test is a single node): a standalone server keeps its
// plain list; in a cluster the list shows every stream on every node, the node filter narrows it
// to one node or goes back to this server's own list, and an action on another node is sent to
// this server only after a confirmation (turning on needs none); an observer sees no actions.
import type { Page, Route } from '@playwright/test';
import { expect, test } from './test';
import { login, signedIn } from './helpers';
import { envelope } from './cluster-mock';

const cell = (node: string, state: string, extra: Record<string, unknown> = {}) => ({
  node,
  state,
  enabled: state !== 'off',
  bitrate_bps: state === 'onair' ? 4_200_000 : 0,
  viewers: state === 'onair' ? 12 : 0,
  stage: 'local',
  ...extra,
});

const clusterStreams = () => ({
  enabled: true,
  node: 'n1',
  nodes: [
    { id: 'n1', is_self: true, state: 'up', source: 'live', streams: 2, on_air: 2 },
    { id: 'n2', is_self: false, state: 'up', source: 'live', dashboard_url: 'https://n2.test:8000', streams: 3, on_air: 1 },
    { id: 'n3', is_self: false, state: 'down', source: 'none', error: 'connection refused', streams: 0, on_air: 0 },
  ],
  streams: [
    { id: 'film', name: 'Film', local: false, nodes: [cell('n2', 'off')] },
    { id: 'news', name: 'News', category: 'Info', local: true, nodes: [cell('n1', 'onair'), cell('n2', 'error')] },
    { id: 'sport', name: 'Sport', local: true, nodes: [cell('n1', 'onair'), cell('n2', 'onair', { stage: 'deliver' })] },
  ],
});

interface Posted {
  path: string;
}

async function mockClusterStreams(page: Page): Promise<Posted[]> {
  const posts: Posted[] = [];
  await page.route('**/api/v1/cluster/streams', (route: Route) => route.fulfill(envelope(clusterStreams())));
  await page.route('**/api/v1/cluster/nodes/*/streams/*/*', (route: Route) => {
    posts.push({ path: new URL(route.request().url()).pathname });
    return route.fulfill(envelope({ restarted: true }));
  });
  return posts;
}

test('a standalone server keeps its plain stream list, without a node filter', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await expect(page.getByRole('heading', { name: 'Streams', exact: true })).toBeVisible();
  await expect(page.getByRole('table', { name: 'Streams on every node' })).toHaveCount(0);
  await expect(page.getByRole('group', { name: 'Node' })).toHaveCount(0);
});

test('every stream on every node, and the node filter', async ({ page }) => {
  await mockClusterStreams(page);
  await login(page, 'admin');
  await page.goto('/#/streams');
  const nodes = page.getByRole('group', { name: 'Node' });
  await expect(nodes.getByRole('button', { name: 'All nodes' })).toHaveAttribute('aria-pressed', 'true');

  const matrix = page.getByRole('table', { name: 'Streams on every node' });
  await expect(matrix).toBeVisible();
  await expect(matrix.locator('thead th')).toHaveText(['Stream', /n1 \(this server\)/, /n2/, /n3/]);
  await expect(matrix.locator('tbody tr')).toHaveCount(3);
  await expect(matrix.getByRole('button', { name: 'News on n1: On air' })).toContainText('4.20 Mbit/s');
  await expect(matrix.getByRole('button', { name: 'News on n1: On air' })).toContainText('12 viewers');
  await expect(matrix.getByRole('button', { name: 'News on n2: Error' })).toBeVisible();
  await expect(matrix.getByRole('button', { name: 'Sport on n2: On air' })).toContainText('Deliver');
  await expect(page.getByTestId('cluster-streams-summary')).toHaveText('3 streams on 3 nodes, 1 not on air everywhere');
  await expect(page.getByRole('note').filter({ hasText: 'n3 does not answer' })).toBeVisible();

  // The search narrows the list.
  await page.getByRole('searchbox', { name: 'Search streams' }).fill('info');
  await expect(matrix.locator('tbody tr')).toHaveCount(1);
  await page.getByRole('searchbox', { name: 'Search streams' }).fill('');

  // One node: its streams with their actions in the row.
  await nodes.getByRole('button', { name: 'n2' }).click();
  const one = page.getByRole('table', { name: 'Streams on n2' });
  await expect(one.locator('tbody tr')).toHaveCount(3);
  await expect(one.locator('tbody tr').first()).toContainText('Off');
  await expect(page.getByTestId('cluster-streams-summary')).toHaveText('3 streams on n2, 1 not on air');
  // The choice is remembered.
  await page.reload();
  await expect(page.getByRole('table', { name: 'Streams on n2' })).toBeVisible();

  // This server: the usual list of this server.
  await page.getByRole('group', { name: 'Node' }).getByRole('button', { name: /n1/ }).click();
  await expect(page.getByRole('table', { name: 'Streams on every node' })).toHaveCount(0);
  await expect(page.getByRole('table', { name: 'Streams on n2' })).toHaveCount(0);
  await expect(page.getByRole('group', { name: 'View' })).toBeVisible();
});

test('actions on another node: restart and turn off are confirmed, turn on is not', async ({ page }) => {
  const posts = await mockClusterStreams(page);
  await login(page, 'operator');
  await page.goto('/#/streams');
  const matrix = page.getByRole('table', { name: 'Streams on every node' });

  await matrix.getByRole('button', { name: 'News on n2: Error' }).click();
  const menu = page.getByRole('menu', { name: 'News on n2' });
  await expect(menu.getByRole('menuitem', { name: 'Open on n2' })).toHaveAttribute('href', 'https://n2.test:8000/#/streams/news');
  await menu.getByRole('menuitem', { name: 'Restart' }).click();
  const dialog = page.getByRole('dialog', { name: 'Restart News on n2? Viewers there see a short break.' });
  await expect(dialog).toBeVisible();
  expect(posts).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Restart' }).click();
  await expect.poll(() => posts.map((p) => p.path)).toEqual(['/api/v1/cluster/nodes/n2/streams/news/restart']);

  await matrix.getByRole('button', { name: 'Film on n2: Off' }).click();
  await page.getByRole('menu', { name: 'Film on n2' }).getByRole('menuitem', { name: 'Turn on' }).click();
  await expect.poll(() => posts.map((p) => p.path)).toEqual(['/api/v1/cluster/nodes/n2/streams/news/restart', '/api/v1/cluster/nodes/n2/streams/film/start']);

  await matrix.getByRole('button', { name: 'Sport on n1: On air' }).click();
  const sport = page.getByRole('menu', { name: 'Sport on n1' });
  await expect(sport.getByRole('menuitem', { name: 'Open', exact: true })).toHaveAttribute('href', '#/streams/sport');
  await sport.getByRole('menuitem', { name: 'Turn off' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Turn off' }).click();
  await expect.poll(() => posts.length).toBe(3);
  expect(posts[2].path).toBe('/api/v1/cluster/nodes/n1/streams/sport/stop');
});

test('an observer sees the list without actions', async ({ browser }) => {
  const page = await signedIn(browser, 'observer');
  await mockClusterStreams(page);
  await page.goto('/#/streams');
  const matrix = page.getByRole('table', { name: 'Streams on every node' });
  await matrix.getByRole('button', { name: 'News on n2: Error' }).click();
  const menu = page.getByRole('menu', { name: 'News on n2' });
  await expect(menu.getByRole('menuitem', { name: 'Open on n2' })).toBeVisible();
  await expect(menu.getByRole('menuitem', { name: 'Restart' })).toHaveCount(0);
  await page.getByRole('group', { name: 'Node' }).getByRole('button', { name: 'n2' }).click();
  await expect(page.getByRole('table', { name: 'Streams on n2' }).getByRole('button', { name: 'Restart' })).toHaveCount(0);
});
