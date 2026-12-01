// The stream list and the mosaic.
import { expect, test } from '@playwright/test';
import { login } from './helpers';

test('stream list: status chips with counts, sort, view toggles and the pagination footer', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  const rows = page.locator('tbody tr.row');
  await expect(rows.first()).toBeVisible();
  const total = await rows.count();
  await expect(page.getByText(new RegExp(`^1.${total} of ${total}$`))).toBeVisible();

  const chips = page.getByRole('group', { name: 'Filter by status' });
  for (const name of ['Online', 'Waiting', 'Disabled', 'Error']) {
    await expect(chips.getByRole('button', { name: new RegExp(`^${name} \\(\\d+\\)$`) })).toBeVisible();
  }
  // A chip filters; the same chip again turns the filter off.
  await chips.getByRole('button', { name: /^Error/ }).click();
  await expect(chips.getByRole('button', { name: /^Error/ })).toHaveAttribute('aria-pressed', 'true');
  expect(await rows.count()).toBeLessThanOrEqual(total);
  await chips.getByRole('button', { name: /^Error/ }).click();
  await expect(rows).toHaveCount(total);

  await page.getByLabel('Sort by').selectOption('name');
  await expect(page.getByRole('button', { name: /^Ascending|^Descending/ })).toBeVisible();
  await page.getByLabel('Sort by').selectOption('config');

  await page.getByLabel('Per page').selectOption('25');
  await page.getByRole('button', { name: 'Compact list' }).click();
  await expect(page.getByRole('button', { name: 'Compact list' })).toHaveAttribute('aria-pressed', 'true');
  await page.getByRole('button', { name: 'Grid' }).click();
  await expect(page.locator('.raster')).toBeVisible();
  await page.getByRole('button', { name: 'List', exact: true }).click();
  await expect(rows.first()).toBeVisible();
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
