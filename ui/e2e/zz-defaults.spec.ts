// Defaults in the dashboard (task 18.7): an empty setting shows its default, a new output starts
// with the defaults of the settings it shows, and "Pin defaults" writes today's defaults into the
// empty settings through the review dialog. This file runs last: pinning changes the e2e config.
import { expect, test } from '@playwright/test';
import { writeFileSync } from 'node:fs';
import { CONFIG, configInFile, login, sectionTab, unsavedBar } from './helpers';

test('an empty setting shows its default on the label line', async ({ page }) => {
  await login(page, 'admin');
  // Settings, Access: the session lifetime is empty in the e2e config.
  await page.goto('/#/settings/access');
  const ttl = page.locator('[data-default]').filter({ hasText: 'Default: 43200 s' });
  await expect(ttl.first()).toBeVisible();

  // An input of a stream: the pacing of a file is not set, its default is shown in the list.
  await page.goto('/#/streams/demo');
  await sectionTab(page, 'Inputs').click();
  await page.getByRole('button', { name: /^Edit input main/ }).click();
  const drawer = page.getByRole('dialog').last();
  await expect(drawer.locator('[data-setting="pace"] [data-default]')).toHaveText('Default: pcr');
});

test('a new output starts with the defaults of the settings it shows', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  await sectionTab(page, 'Outputs').click();
  await page.getByRole('button', { name: 'Add output' }).click();
  await page.getByRole('dialog', { name: 'Add output' }).getByRole('button', { name: /^HLS/ }).click();
  const drawer = page.getByRole('dialog').last();
  await expect(drawer).toContainText('HLS output');
  // Segment length and window are filled with their defaults, so there is nothing to hint at.
  await expect(drawer.locator('[data-setting="segment_s"] input')).toHaveValue('4');
  await expect(drawer.locator('[data-setting="window"] input')).toHaveValue('5');
  await expect(drawer.locator('[data-setting="segment_s"] [data-default]')).toHaveCount(0);
  // Another value brings the hint back.
  await drawer.locator('[data-setting="segment_s"] input').fill('6');
  await expect(drawer.locator('[data-setting="segment_s"] [data-default]')).toHaveText('Default: 4 s');
  await drawer.getByRole('button', { name: 'Done' }).click();
  // Leave the page without saving; the unsaved change is thrown away.
  page.once('dialog', (d) => void d.accept());
  await page.goto('/#/streams');
});

