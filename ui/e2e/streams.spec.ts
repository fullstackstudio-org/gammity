// The Overview, the stream list and the mosaic.
import { expect, test, type Page } from '@playwright/test';
import { login } from './helpers';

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

test('overview: the counts add up to the streams, a count opens the list on that state', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/overview');
  await expect(page.getByRole('heading', { name: 'Overview', exact: true })).toBeVisible();
  await expect(count(page, 'on air')).toBeVisible();
  const total = Number((await page.getByRole('region', { name: 'Stream status' }).locator('.total strong').innerText()).trim());
  expect(total).toBeGreaterThan(1);
  const sum = (await counts(page)).reduce((a, b) => a + b, 0);
  expect(sum).toBe(total);

  // One lamp per stream, each a link to its stream.
  await expect(page.locator('a.lamp')).toHaveCount(total);
  await expect(page.getByRole('heading', { name: 'Needs attention' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Errors, last hour' })).toBeVisible();

  // The count of a state opens the stream list filtered on it.
  await count(page, 'on air').click();
  await expect(page).toHaveURL(/#\/streams$/);
  await expect(count(page, 'on air')).toHaveAttribute('aria-pressed', 'true');
  await page.getByRole('button', { name: 'Show all' }).click();
  await expect(count(page, 'on air')).toHaveAttribute('aria-pressed', 'false');
});

test('overview: the lamps are one keyboard grid', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/overview');
  const lamps = page.locator('a.lamp');
  await expect(lamps.nth(1)).toBeVisible();
  await lamps.first().focus();
  await page.keyboard.press('ArrowRight');
  await expect(lamps.nth(1)).toBeFocused();
  await page.keyboard.press('ArrowLeft');
  await expect(lamps.first()).toBeFocused();
  await page.keyboard.press('End');
  await expect(lamps.last()).toBeFocused();
  // Only one lamp is a tab stop.
  await expect(page.locator('a.lamp[tabindex="0"]')).toHaveCount(1);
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
