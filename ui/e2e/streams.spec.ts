// The Overview, the stream list and the mosaic.
import { expect, test, type Page } from '@playwright/test';
import { login } from './helpers';

// GAMMITY_E2E_SHOTS=<dir> also writes screenshots of the Overview there.
const SHOTS = process.env.GAMMITY_E2E_SHOTS;

const board = (page: Page) => page.getByRole('group', { name: 'Filter by status' });
const count = (page: Page, word: string) => board(page).getByRole('button', { name: new RegExp(`^\\d+ ${word}$`) });
const WORDS = ['on air', 'degraded', 'waiting', 'off air', 'disabled'];

/** The numbers on the five count buttons of the status board. */
async function counts(page: Page): Promise<number[]> {
  const out: number[] = [];
  for (const word of WORDS) {
    const text = (await count(page, word).innerText()).trim();
    out.push(Number(text.match(/\d+/)![0]));
  }
  return out;
}

test('overview: key figures, the status line and a channel wall with every stream', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/overview');
  await expect(page.getByRole('heading', { name: 'Overview', exact: true })).toBeVisible();

  // The first key figure: streams on air out of all streams.
  const figures = page.getByRole('region', { name: 'Key figures' });
  const streams = figures.getByRole('button', { name: /^Streams on air: \d+ of \d+/ });
  await expect(streams).toBeVisible();
  const label = (await streams.getAttribute('aria-label')) ?? '';
  const [, onAir, total] = label.match(/(\d+) of (\d+)/)!.map(Number);
  expect(total).toBeGreaterThan(1);
  expect(onAir).toBeLessThanOrEqual(total);
  for (const name of ['Viewers', 'Inbound', 'Outbound']) await expect(figures.getByText(name, { exact: true })).toBeVisible();

  // Problems first: a Needs attention list, or one calm line when nothing is wrong.
  await expect(page.getByRole('heading', { name: /^Needs attention/ }).or(page.getByText(/^(All \d+ streams on air|Nothing needs attention)$/))).toBeVisible();

  // The wall: one tile per stream (the test config has fewer than 24), each a link to its stream.
  const channels = page.getByRole('region', { name: /^Channels/ });
  const tiles = channels.locator('a.tile');
  await expect(tiles).toHaveCount(total);
  await expect(channels.locator('a[href="#/streams/demo"]')).toBeVisible();

  // With broken streams the wall filters on them.
  const problems = channels.getByRole('button', { name: /^Problems/ });
  if (await problems.isVisible()) {
    const n = Number((await problems.innerText()).match(/\d+/)![0]);
    await problems.click();
    await expect(tiles).toHaveCount(n);
    await channels.getByRole('button', { name: 'All', exact: true }).click();
    await expect(tiles).toHaveCount(total);
  }

  await expect(page.getByRole('heading', { name: 'Traffic, last hour' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Viewers, last hour' })).toBeVisible();
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/overview.png`, fullPage: true });

  // The streams figure opens the stream list.
  await streams.click();
  await expect(page).toHaveURL(/#\/streams$/);
  await expect(count(page, 'on air')).toBeVisible();
});

test('overview at phone width: no sideways scroll', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await login(page, 'admin');
  await page.goto('/#/overview');
  await expect(page.getByRole('region', { name: /^Channels/ }).locator('a.tile').first()).toBeVisible();
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(0);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/overview-phone.png`, fullPage: true });
});

test('stream list: counts filter, sort, view toggles, columns and the pagination footer', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  const rows = page.locator('tbody tr.row');
  await expect(rows.first()).toBeVisible();
  const total = await rows.count();
  await expect(page.getByText(new RegExp(`^1.${total} of ${total}$`))).toBeVisible();

  // The counts add up to the list.
  expect((await counts(page)).reduce((a, b) => a + b, 0)).toBe(total);

  // A count filters; the same count again turns the filter off.
  const onAir = count(page, 'on air');
  const n = Number((await onAir.innerText()).match(/\d+/)![0]);
  await onAir.click();
  await expect(onAir).toHaveAttribute('aria-pressed', 'true');
  await expect(rows).toHaveCount(n);
  await onAir.click();
  await expect(rows).toHaveCount(total);

  await page.getByLabel('Sort by').selectOption('name');
  await expect(page.getByRole('button', { name: /^Ascending|^Descending/ })).toBeVisible();
  await page.getByLabel('Sort by').selectOption('attention');

  // `/` jumps to the search.
  await page.locator('main').click({ position: { x: 5, y: 5 } });
  await page.keyboard.press('/');
  await expect(page.getByRole('searchbox', { name: 'Search streams' })).toBeFocused();
  await page.keyboard.press('Escape');
  await page.getByRole('searchbox', { name: 'Search streams' }).blur();

  // The detailed list (the default) shows input, processing, DVR and output per stream.
  for (const name of ['Stream', 'Input', 'Processing', 'DVR', 'Output']) {
    await expect(page.getByRole('columnheader', { name, exact: true })).toBeVisible();
  }
  await expect(rows.first().getByText(/^(Always on|On demand)$/)).toBeVisible();
  await expect(page.locator('tbody tr.row', { hasText: 'On demand' }).first()).toBeVisible();
  // The input details list every input in failover order.
  await rows.first().getByRole('button', { name: /^Inputs of / }).click();
  await expect(page.getByRole('dialog', { name: /^Inputs of / }).getByText('Inputs, in failover order')).toBeVisible();
  await page.keyboard.press('Escape');
  // The output labels expand into the list of outputs.
  const all = rows.first().getByRole('button', { name: /^All outputs of / });
  await all.click();
  await expect(rows.first().getByRole('button', { name: /^Fewer outputs of / })).toHaveAttribute('aria-expanded', 'true');
  await rows.first().getByRole('button', { name: /^Fewer outputs of / }).click();
  // A column can be turned off and on again.
  await page.getByRole('button', { name: /^Columns/ }).click();
  await page.getByRole('checkbox', { name: 'Processing' }).uncheck();
  await expect(page.getByRole('columnheader', { name: 'Processing' })).toHaveCount(0);
  await page.getByRole('checkbox', { name: 'Processing' }).check();
  await expect(page.getByRole('columnheader', { name: 'Processing' })).toBeVisible();
  await page.getByRole('button', { name: /^Columns/ }).click();

  // Optional columns are off by default and come from the Columns menu.
  await expect(page.getByRole('columnheader', { name: 'Category' })).toHaveCount(0);
  await page.getByRole('button', { name: /^Columns/ }).click();
  await page.getByRole('checkbox', { name: 'Category' }).check();
  await expect(page.getByRole('columnheader', { name: 'Category' })).toBeVisible();
  await page.getByRole('checkbox', { name: 'Category' }).uncheck();

  await page.getByLabel('Per page').selectOption('25');
  await page.getByRole('button', { name: 'Compact list' }).click();
  await expect(page.getByRole('button', { name: 'Compact list' })).toHaveAttribute('aria-pressed', 'true');
  await page.getByRole('button', { name: 'Grid' }).click();
  await expect(page.locator('.raster')).toBeVisible();
  await page.getByRole('button', { name: 'List', exact: true }).click();
  await expect(rows.first()).toBeVisible();
});

test('stream list: a search with no result says so and clears', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByRole('searchbox', { name: 'Search streams' }).fill('no-such-stream-xyz');
  await expect(page.getByText('No stream matches "no-such-stream-xyz".')).toBeVisible();
  await page.getByRole('button', { name: 'Clear filters' }).click();
  await expect(page.locator('tbody tr.row').first()).toBeVisible();
});

test('stream list at phone width: no sideways scroll', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await login(page, 'admin');
  await page.goto('/#/streams');
  await expect(page.locator('tbody tr.row').first()).toBeVisible();
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(0);
});

test('mosaic: every stream on the wall, full screen hides the chrome', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/mosaic');
  await expect(page.getByRole('heading', { name: 'Mosaic' })).toBeVisible();
  // Earlier tests rename the demo stream: find the tiles by their links.
  const wall = page.locator('main');
  await expect(wall.locator('a[href="#/streams/demo"]')).toBeVisible();
  await expect(wall.getByRole('link', { name: /Second channel/ })).toBeVisible();
  await page.getByLabel('Columns').selectOption('2');
  await page.getByRole('button', { name: 'Full screen' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeHidden();
  await expect(wall.locator('a[href="#/streams/demo"]')).toBeVisible();
  await page.getByRole('button', { name: 'Leave full screen' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
  // A wall screen opens the kiosk mode straight from the URL.
  await page.goto('/#/mosaic?kiosk=1');
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeHidden();
});
