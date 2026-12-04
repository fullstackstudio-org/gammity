// The cluster views of the dashboard (task 15.14), against the real dashboard server with the
// cluster mocked: the server under test is a single node, so the cluster section of the config, the
// `cluster` WebSocket topic and the cluster endpoints are answered here (see cluster-mock.ts).
// What is checked is what the dashboard does with them: the nodes table and its warnings, drain and
// standby switch only after a confirmation, the topology drawing the flows and filtering them, a
// move shown before it is made, and the placement form changing only what the person changed.
import { expect, test } from '@playwright/test';
import { confirmSave, login, reviewButton } from './helpers';
import { jobs, mockCluster, overview, standbyView } from './cluster-mock';

test('nodes: state, roles, load per resource, GPUs, clock and config sync, controller and term', async ({ page }) => {
  await mockCluster(page);
  await login(page, 'admin');
  await page.goto('/#/nodes');
  // A cluster opens on the list, with the cluster views as tabs.
  await expect(page.getByRole('navigation', { name: 'Nodes sections' }).getByRole('link', { name: 'Nodes' })).toHaveAttribute('aria-current', 'page');
  const list = page.getByRole('list', { name: 'Nodes' });
  await expect(list.locator('li.nrow')).toHaveCount(4);
  const n1 = list.locator('li[data-node="n1"]');
  await expect(n1).toContainText('This server');
  await expect(n1.getByRole('meter', { name: 'CPU of n1' })).toHaveAttribute('aria-valuenow', '35');
  await expect(n1.getByRole('meter', { name: 'Sessions of n1' })).toHaveAttribute('aria-valuenow', '15');
  await expect(list.locator('li[data-node="n3"]')).toContainText('Out of sync');
  await expect(list.locator('li[data-node="n3"]')).toContainText('transcode');
  const n4 = list.locator('li[data-node="n4"]');
  await expect(n4.getByRole('meter', { name: 'Sessions of n4' })).toHaveAttribute('aria-valuenow', '95');
  // The warnings are listed above the list.
  await expect(page.getByRole('list', { name: 'Warnings' })).toContainText('n3: Out of sync');

  // The page of a node: its GPUs, clock and config sync, and the controller and its term on the controller itself.
  await list.locator('li[data-node="n3"]').getByRole('link', { name: 'n3', exact: true }).click();
  const n3 = page.getByTestId('node-page');
  await expect(n3).toContainText('RTX 2080');
  await expect(n3.getByRole('table', { name: 'GPUs of the node' })).toContainText('3');
  await expect(n3).toContainText('7.4 s');
  await expect(n3).toContainText('too far apart');
  await expect(n3).toContainText('Out of sync');
});

test('maintenance asks first and then starts; ending it is one click; an observer can only look', async ({ page, browser }) => {
  const mock = await mockCluster(page);
  await login(page, 'admin');
  await page.goto('/#/nodes');
  const row = page.locator('li[data-node="n2"]');
  await row.getByRole('button', { name: 'Maintenance', exact: true }).click();
  await expect(row.getByText('Put n2 in maintenance?')).toBeVisible();
  expect(mock.posts).toHaveLength(0);
  await row.getByRole('button', { name: 'Cancel' }).click();
  expect(mock.posts).toHaveLength(0);
  await row.getByRole('button', { name: 'Maintenance', exact: true }).click();
  await row.locator('[data-confirm-action]').click();
  await expect.poll(() => mock.posts.map((p) => p.path)).toEqual(['/api/v1/cluster/nodes/n2/drain']);
  // A node in maintenance is offered End maintenance.
  const draining = page.locator('li[data-node="n4"]');
  await draining.getByRole('button', { name: 'End maintenance' }).click();
  await expect.poll(() => mock.posts.map((p) => p.path)).toEqual(['/api/v1/cluster/nodes/n2/drain', '/api/v1/cluster/nodes/n4/undrain']);

  const observer = await browser.newContext();
  const view = await observer.newPage();
  await mockCluster(view);
  await login(view, 'observer');
  await view.goto('/#/nodes');
  await expect(view.locator('li[data-node="n2"]')).toBeVisible();
  await expect(view.getByRole('button', { name: /Maintenance/ })).toHaveCount(0);
  await observer.close();
});

test('standby: both nodes, the peer, the witnesses, and a switch only after a confirmation', async ({ page }) => {
  const mock = await mockCluster(page);
  await login(page, 'admin');
  await page.goto('/#/nodes');
  const panel = page.getByRole('region', { name: 'Standby pair' });
  await expect(panel).toContainText('Active');
  await expect(panel).toContainText('Passive');
  await expect(panel).toContainText('1 of 2 reachable');
  await panel.getByRole('button', { name: 'Hand over to n2' }).click();
  await expect(panel.getByText('Hand the active role to n2?')).toBeVisible();
  expect(mock.posts).toHaveLength(0);
  await panel.locator('[data-confirm-action]').click();
  await expect.poll(() => mock.posts.map((p) => `${p.path} ${JSON.stringify(p.body)}`)).toEqual(['/api/v1/cluster/standby/switch {}']);
  // No force while the peer answers.
  await expect(panel.getByRole('button', { name: /force/i })).toHaveCount(0);
});

test('standby: force is offered only when the peer is down, with its warning and a confirmation', async ({ page }) => {
  const down = standbyView({ role: 'passive', peer: { id: 'n2', up: false, error: 'connection refused' } });
  const mock = await mockCluster(page, { overview: overview({ standby: down }) });
  await login(page, 'admin');
  await page.goto('/#/nodes');
  const panel = page.getByRole('region', { name: 'Standby pair' });
  await expect(panel).toContainText('Not answering');
  await expect(panel).toContainText('only when you know the other node is not on air');
  // The plain switch is not on offer: nothing can be handed over to a node that does not answer.
  await expect(panel.getByRole('button', { name: /^Make n1 active/ })).toHaveCount(0);
  await panel.getByRole('button', { name: 'Promote anyway (force)' }).click();
  await expect(panel.getByText(/Two active nodes would both send/)).toBeVisible();
  expect(mock.posts).toHaveLength(0);
  await panel.locator('[data-confirm-action]').click();
  await expect.poll(() => mock.posts.map((p) => `${p.path} ${JSON.stringify(p.body)}`)).toEqual(['/api/v1/cluster/standby/switch {"force":true}']);
});

test('topology: groups as columns in stage order, flows with a bitrate, filters and click-through', async ({ page }) => {
  await mockCluster(page);
  await login(page, 'admin');
  await page.goto('/#/nodes/topology');
  const svg = page.getByRole('group', { name: 'Groups as columns, streams as flows' });
  await expect(svg).toBeVisible();
  const columns = await svg.locator('g[data-group]').evaluateAll((els) => els.map((e) => e.getAttribute('data-group')));
  expect(columns).toEqual(['in', 'tc', 'edge']);
  // news: ingest -> transcode, record and deliver; sport: deliver. One line per pair of slots.
  await expect(svg.locator('g[data-edge]')).toHaveCount(4);
  await expect(svg.locator('g[data-edge][data-state="ok"]').first()).toBeVisible();
  await expect(svg).toContainText('8.00 Mbit/s');
  const flows = page.getByRole('table', { name: 'Flows' });
  await expect(flows.locator('tbody tr')).toHaveCount(4);

  // Filter by stream.
  await page.getByLabel('Stream', { exact: true }).selectOption('sport');
  await expect(flows.locator('tbody tr')).toHaveCount(1);
  await expect(flows.locator('tbody tr').first()).toContainText('sport');
  await page.getByRole('button', { name: 'Clear filter' }).click();
  // Filter by node.
  await page.getByLabel('Node', { exact: true }).selectOption('n3');
  await expect(flows.locator('tbody tr')).toHaveCount(1);
  await expect(flows.locator('tbody tr').first()).toContainText('tc/n3');
  await page.getByRole('button', { name: 'Clear filter' }).click();

  // Selecting a line lists its flows; each links to the stream on the node that runs it.
  await svg.locator('path[role="button"]').first().dispatchEvent('click');
  await expect(page.getByRole('heading', { name: 'Flows on the selected line' })).toBeVisible();
  const first = flows.locator('tbody tr').first();
  await expect(first.getByRole('link', { name: /^On n1/ })).toHaveAttribute('href', /#\/streams\/news$/);
  // Another node's stream opens on that node's dashboard.
  await page.getByRole('button', { name: 'Show all flows' }).click();
  await expect(flows.locator('tbody tr[data-flow="news"]').filter({ hasText: 'tc/n3' }).getByRole('link', { name: 'On n3' })).toHaveAttribute('href', 'https://n3.test:8000/#/streams/news');

  // Zoomed out the flows are summed per group pair.
  for (let i = 0; i < 5; i++) await page.getByRole('button', { name: 'Zoom out' }).click();
  await expect(svg).toHaveAttribute('data-aggregated', 'true');
  await expect(svg.locator('g[data-edge]')).toHaveCount(3);
  await page.locator('#tp-detail').selectOption('flows');
  await expect(svg).toHaveAttribute('data-aggregated', 'false');
});

test('jobs: pending ones with their reason, a move is previewed before it is made', async ({ page }) => {
  const pending = jobs();
  pending.jobs.push({ id: 'transcode:other', kind: 'transcode', subject: 'other', group: 'tc', node: null, state: 'pending', pending: { code: 'no_capacity', message: 'no node of tc has room' }, priority: 0 });
  const mock = await mockCluster(page, { jobs: pending });
  await login(page, 'admin');
  await page.goto('/#/nodes/jobs');
  const table = page.getByRole('table', { name: 'Jobs', exact: true });
  // Pending jobs come first with the reason they wait.
  await expect(table.locator('tbody tr').first()).toContainText('transcode:other');
  await expect(table.locator('tbody tr').first()).toContainText('no node of tc has room');

  const row = table.locator('tr[data-job="ingest:news"]');
  await row.getByRole('button', { name: 'Move…' }).click();
  await page.getByLabel('Move ingest:news to').selectOption('n2');
  await page.getByRole('button', { name: 'Preview' }).click();
  const preview = page.getByRole('region', { name: 'Preview of Move ingest:news' });
  await expect(preview).toContainText('n1 to n2');
  expect(mock.posts.map((p) => p.path)).toEqual(['/api/v1/cluster/jobs/ingest%3Anews/move?preview=1']);
  await preview.getByRole('button', { name: 'Apply' }).click();
  await expect.poll(() => mock.posts.map((p) => p.path)).toEqual(['/api/v1/cluster/jobs/ingest%3Anews/move?preview=1', '/api/v1/cluster/jobs/ingest%3Anews/move']);
  await expect(page.getByRole('list', { name: 'Recent moves' })).toContainText('ingest:news');

  // Maintenance is previewed as the jobs the node holds.
  await page.getByRole('table', { name: 'Jobs per node' }).locator('tr[data-node="n2"]').getByRole('button', { name: 'Maintenance…' }).click();
  const drain = page.getByRole('region', { name: 'Preview of Maintenance of n2' });
  await expect(drain).toContainText('ingest:sport');
  await expect(drain).toContainText('dvr:news#0');
});

test('archives and balancer: the lag of a copy, the weights and the last decisions', async ({ page }) => {
  await mockCluster(page);
  await login(page, 'admin');
  await page.goto('/#/nodes/dvr');
  const copy = page.getByRole('table', { name: 'Archives of news' }).locator('tr[data-node="n2"]');
  await expect(copy).toContainText('Copies');
  await expect(copy).toContainText('13 min');
  await expect(copy).toContainText('50.0 MB');
  await page.goto('/#/nodes/balancer');
  await expect(page.getByRole('table', { name: 'Balancer nodes' }).locator('tr[data-node="n5"]')).toContainText('Available');
  await expect(page.getByRole('table', { name: 'Balancer decisions' })).toContainText('news');
});

test('placement form: pick the groups, the review shows only what changed, and the stream is saved with it', async ({ page }) => {
  const mock = await mockCluster(page);
  await login(page, 'admin');
  await page.goto('/#/streams/demo/cluster');
  await expect(page.getByRole('navigation', { name: 'Stream sections' }).getByRole('link', { name: 'Cluster' })).toBeVisible();
  const form = page.locator('[data-placement-form="stream"]');
  await expect(form).toBeVisible();
  // Not placed yet: only the switch.
  await expect(form.getByLabel('Ingest group')).toHaveCount(0);
  await form.getByRole('switch', { name: /Let the cluster place this stream/ }).check();
  // Only groups that share the role are offered, with a capacity hint.
  await expect(form.getByLabel('Ingest group').locator('option')).toHaveText(['in']);
  await expect(form).toContainText('2 of 2 nodes up');
  await form.getByRole('checkbox', { name: /^edge/ }).check();
  await form.getByRole('switch', { name: /Record on DVR nodes/ }).check();
  await form.getByLabel('Number of recordings').fill('2');
  await form.getByLabel('Number of recordings').press('Tab');

  await reviewButton(page).click();
  const review = page.getByRole('dialog');
  const diff = review.getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('"placement"');
  await expect(diff).toContainText('"ingest": "in"');
  await expect(diff).toContainText('"deliver"');
  await expect(diff).toContainText('"replicas": 2');
  // Settings left at their default are not written.
  await expect(diff).not.toContainText('priority');
  await expect(diff).not.toContainText('zone');
  await confirmSave(page);
  await expect.poll(() => mock.streamPuts.length).toBe(1);
  expect(mock.streamPuts[0].body.placement).toEqual({ ingest: 'in', deliver: ['edge'], dvr: { group: 'in', replicas: 2 } });
});

test('without a cluster the stream settings keep the plain placement field and the Nodes page has no cluster views', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/settings');
  await expect(page.locator('[data-placement-form]')).toHaveCount(0);
  await expect(page.locator('[data-setting="placement"]')).toBeAttached();
  await expect(page.getByRole('navigation', { name: 'Stream sections' }).getByRole('link', { name: 'Cluster' })).toHaveCount(0);
  await page.goto('/#/cluster');
  await expect(page).toHaveURL(/#\/nodes$/);
  await expect(page.getByRole('heading', { name: 'Nodes', exact: true }).first()).toBeVisible();
  await expect(page.getByRole('link', { name: 'Topology' })).toHaveCount(0);
});
