// An idle on-demand stream: one calm state message per frame, never two texts on top of each other.
import { expect, test, type Locator } from '@playwright/test';
import { login } from './helpers';

const SHOTS = process.env.GAMMITY_E2E_SHOTS;

/** The state texts a frame shows: the headline and, when there is one, the preview note. */
const texts = (frame: Locator) => frame.locator('.head, .note');

test('mosaic: an idle on-demand tile shows exactly one state text', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/mosaic');
  const tile = page.getByRole('link', { name: /^Lazy channel, on demand/ });
  await expect(tile).toBeVisible();
  const frame = tile.locator('.frame');
  await expect(frame.locator('.head')).toHaveText('Idle (on demand)');
  // Give the on-demand picture request time to fail, then check again.
  await page.waitForTimeout(1500);
  if (SHOTS) await tile.screenshot({ path: `${SHOTS}/mosaic-tile.png` });
  await expect(texts(frame)).toHaveCount(1);
  await expect(frame).not.toContainText('keyframe');
});

test('grid view and stream page: idle on-demand shows one state text', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByRole('button', { name: 'Grid' }).click();
  const tile = page.getByRole('link', { name: /^Lazy channel, on demand/ });
  await expect(tile).toBeVisible();
  await page.waitForTimeout(1500);
  if (SHOTS) await tile.screenshot({ path: `${SHOTS}/grid-tile.png` });
  await expect(texts(tile.locator('.frame'))).toHaveCount(1);

  // The stream page: the thumbnail on the overview and the large frame of the Preview dialog.
  await page.goto('/#/streams/lazy');
  await expect(page.locator('.thumb .frame .head')).toHaveText('Idle (on demand)');
  await page.getByRole('button', { name: 'Preview', exact: true }).click();
  const frame = page.getByRole('dialog').locator('.frame.large');
  await expect(frame.locator('.head')).toHaveText('Idle (on demand)');
  await page.waitForTimeout(1500);
  if (SHOTS) await frame.screenshot({ path: `${SHOTS}/stream-page.png` });
  await expect(texts(frame)).toHaveCount(1);
  await expect(texts(page.locator('.thumb .frame'))).toHaveCount(1);
});
