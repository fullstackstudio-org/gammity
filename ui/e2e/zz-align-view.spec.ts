// The alignment view under Nodes (Nodes, Alignment): every aligned channel in one table from the
// `align` topic (mocked: the server under test is a single node), the "Not aligned" filter, the
// member table of a row, the clock bound per server and the bulk "Tighten".
// Named zz- so it runs after the other specs.
//
// With ALIGN_SHOTS=<dir> the test writes a light-theme screenshot there.

import { expect, test, type Page } from '@playwright/test';
import { join } from 'node:path';
import { mockCluster, nodesOf, type Obj } from './cluster-mock';
import { login } from './helpers';

const SHOTS = process.env.ALIGN_SHOTS;

const member = (node: string, extra: Obj = {}): Obj => ({ node, present: true, state: 'aligned', delay_ms: 21000, lag_ms: 12000, floor_ms: 3000, max_ms: 45000, error_ms: 30, clock_uncertain_ms: 4, ...extra });
const set = (key: string, members: Obj[], extra: Obj = {}): Obj => {
  const present = members.filter((m) => m.present).length;
  return { key, generation: 4, target_ms: 21000, spread_ms: 40, worst_error_ms: 32, present, aligned: members.filter((m) => m.present && m.state === 'aligned').length, members, ...extra };
};

const topic = (): Obj => ({
  controller: 'n1',
  decider: true,
  node: 'n1',
  streams: [],
  sets: [
    set('news-hd', [member('n1', { lag_ms: 0, delay_ms: 33000 }), member('n2'), member('n3', { clock_uncertain_ms: 9 })], { target_ms: 33000 }),
    set('sport-1', [member('n1', { lag_ms: 0 }), member('n2', { state: 'behind', reason: 'too_far_behind', delay_ms: 3000, lag_ms: 52000, error_ms: 600, clock_uncertain_ms: 140 }), { node: 'n3', present: false, state: 'absent', lag_ms: 30000 }], {
      target_ms: 45000,
      spread_ms: 620,
      worst_error_ms: 600,
    }),
    set('kids', [member('n1', { lag_ms: 0 }), member('n2', { lag_ms: 800 })], { target_ms: 3800 }),
    set('movies', [member('n1', { lag_ms: 0 }), member('n2', { lag_ms: 1200 })], { target_ms: 4200 }),
  ],
});

async function mockAlign(page: Page) {
  const cluster = await mockCluster(page);
  let current = topic();
  const sockets: { send: (m: string) => void }[] = [];
  // One handler for the whole socket (a later route replaces the earlier one): the cluster and nodes
  // topics as the cluster mock answers them, and the align topic from here.
  await page.routeWebSocket(/\/api\/v1\/ws/, (ws) => {
    const server = ws.connectToServer();
    sockets.push(ws);
    ws.onMessage((m) => {
      server.send(m);
      try {
        const j = JSON.parse(String(m)) as { type?: string; topics?: string[] };
        if (j.type !== 'subscribe') return;
        if (j.topics?.includes('cluster')) ws.send(JSON.stringify({ type: 'cluster.snapshot', ...cluster.live }));
        if (j.topics?.includes('nodes')) ws.send(JSON.stringify({ type: 'nodes.snapshot', ...nodesOf(cluster.live.overview) }));
        if (j.topics?.includes('align')) ws.send(JSON.stringify({ type: 'align.snapshot', ...current }));
      } catch {
        // Not JSON.
      }
    });
    server.onMessage((m) => {
      try {
        const type = String((JSON.parse(String(m)) as { type?: string }).type);
        if (type.startsWith('cluster.') || type.startsWith('nodes.') || type.startsWith('align.')) return;
      } catch {
        // Passed on as it is.
      }
      ws.send(m);
    });
  });
  return {
    cluster,
    push(next: Obj) {
      current = next;
      for (const s of sockets) s.send(JSON.stringify({ type: 'align.update', ...current }));
    },
  };
}

test('the alignment tab lists every aligned channel, filters the ones that are not, and opens a member table', async ({ page }) => {
  await mockAlign(page);
  await login(page, 'admin');
  await page.goto('/#/nodes/align');
  await expect(page.getByRole('link', { name: 'Alignment' })).toHaveAttribute('aria-current', 'page');

  const table = page.getByRole('table', { name: 'Aligned channels' });
  await expect(table.locator('tbody > tr[data-channel]')).toHaveCount(4);
  // The channel that is not aligned comes first, with what is wrong in numbers.
  await expect(table.locator('tbody > tr[data-channel]').first()).toHaveAttribute('data-channel', 'sport-1');
  const sport = table.locator('tr[data-channel="sport-1"]');
  await expect(sport).toContainText('1 of 3');
  await expect(sport).toContainText('1 absent');
  await expect(sport).toContainText('45.0 s');
  await expect(sport).toContainText('620 ms');
  await expect(sport).toContainText('600 ms');
  await expect(table.locator('tr[data-channel="news-hd"]')).toContainText('3 of 3');
  await expect(page.locator('[data-align="not-aligned"]')).toHaveText('1');

  // A row opens the table of its servers; an absent one shows as absent.
  await sport.getByRole('button', { name: 'sport-1' }).click();
  const members = page.getByRole('table', { name: 'Servers of sport-1' });
  await expect(members.locator('tr[data-member="n1"]')).toContainText('(this server)');
  await expect(members.locator('tr[data-member="n2"]')).toContainText('Behind');
  await expect(members.locator('tr[data-member="n2"]')).toContainText('+52.0 s');
  await expect(members.locator('tr[data-member="n3"]')).toContainText('Absent');
  await expect(members.locator('tr[data-member="n3"]')).not.toContainText('Aligned');

  // "Not aligned" keeps only the channel that needs a look.
  await page.getByRole('button', { name: /^Not aligned/ }).click();
  await expect(table.locator('tbody > tr[data-channel]')).toHaveCount(1);
  await page.getByRole('button', { name: /^All/ }).click();
  await expect(table.locator('tbody > tr[data-channel]')).toHaveCount(4);

  // The clock bound per server: the one above 100 ms is marked, the others are not.
  const clocks = page.getByRole('table', { name: 'Clock bound per server' });
  await expect(clocks.locator('tr[data-clock="n2"]')).toContainText('140 ms');
  await expect(clocks.locator('tr[data-clock="n2"]')).toContainText('Above 100 ms');
  await expect(clocks.locator('tr[data-clock="n3"]')).not.toContainText('Above');
  await expect(clocks.locator('[data-align="clock-high"]')).toHaveCount(1);

  // n4 is in the cluster but in no set: it is named in the note on servers that do not take part.
  await expect(page.locator('[data-align="unsupported"]')).toContainText('n4');
  await expect(page.locator('[data-align="unsupported"]')).toContainText('does not know alignment yet');
  if (SHOTS) {
    await page.setViewportSize({ width: 1280, height: 1250 });
    await page.waitForTimeout(500);
    await page.screenshot({ path: join(SHOTS, 'cluster-alignment.png') });
  }
});

test('the table follows the topic: a channel that becomes aligned leaves the filter', async ({ page }) => {
  const mock = await mockAlign(page);
  await login(page, 'admin');
  await page.goto('/#/nodes/align');
  await page.getByRole('button', { name: /^Not aligned/ }).click();
  const table = page.getByRole('table', { name: 'Aligned channels' });
  await expect(table.locator('tbody > tr[data-channel]')).toHaveCount(1);
  const next = topic();
  (next.sets as Obj[])[1] = set('sport-1', [member('n1', { lag_ms: 0 }), member('n2'), member('n3')], { target_ms: 45000 });
  mock.push(next);
  await expect(page.locator('[data-align="none"]')).toHaveText('Every channel is aligned.');
  await expect(page.locator('[data-align="not-aligned"]')).toHaveText('0');
});

test('bulk Tighten: the confirmation names the skip, and nothing is sent until it is confirmed', async ({ page }) => {
  const mock = await mockAlign(page);
  await login(page, 'admin');
  await page.goto('/#/nodes/align');
  const table = page.getByRole('table', { name: 'Aligned channels' });
  await expect(page.getByRole('button', { name: 'Tighten', exact: true })).toHaveCount(0);

  await table.getByLabel('Select news-hd').check();
  await table.getByLabel('Select sport-1').check();
  await expect(page.locator('[data-align="selected"]')).toHaveText('2 selected');
  await page.getByRole('button', { name: 'Tighten', exact: true }).click();
  const ask = page.getByRole('dialog', { name: 'Tighten 2 channels?' });
  await expect(ask).toContainText('smallest delay that fits the servers that are here');
  await expect(ask).toContainText('skip picture');
  await expect(ask).toContainText('Servers that are absent are not counted');
  expect(mock.cluster.posts).toEqual([]);
  await ask.getByRole('button', { name: 'Cancel' }).click();
  expect(mock.cluster.posts).toEqual([]);

  await page.getByRole('button', { name: 'Tighten', exact: true }).click();
  await page.getByRole('dialog', { name: 'Tighten 2 channels?' }).getByRole('button', { name: 'Tighten', exact: true }).click();
  await expect.poll(() => mock.cluster.posts.length).toBe(1);
  expect(mock.cluster.posts[0].path).toBe('/api/v1/cluster/align/retarget');
  const body = mock.cluster.posts[0].body as { ids: string[]; action: string };
  expect(body.action).toBe('tighten');
  expect([...body.ids].sort()).toEqual(['news-hd', 'sport-1']);
});
