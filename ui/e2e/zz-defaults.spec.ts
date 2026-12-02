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

test('Pin defaults on a stream fills the empty settings and goes through the review', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/second');
  await expect(unsavedBar(page)).toContainText('No changes');
  await page.getByRole('button', { name: 'Pin defaults' }).click();
  await expect(page.getByText(/filled with their default/)).toBeVisible();
  await expect(unsavedBar(page)).toContainText('unsaved');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('"timeout_s": 5');
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => configInFile().streams.find((s: { id: string }) => s.id === 'second').inputs[0].timeout_s).toBe(5);
});

test('Pin all defaults shows the counts per section and writes after the review', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/system');
  const card = page.getByTestId('pin-defaults');
  // The e2e config leaves two settings out whose default changed in a release.
  await expect(card.locator('[data-changed-default="settings.update.api"]')).toContainText('changed from false to true');
  await card.getByRole('button', { name: 'Pin all defaults' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toContainText(/Writes \d+ defaults into settings that are empty now/);
  await expect(dialog).toContainText('streams');
  await dialog.getByRole('button', { name: /^Pin defaults/ }).click();
  await expect(page.getByText(/^Pinned \d+ defaults/)).toBeVisible();
  const config = configInFile();
  // Every input of every stream now has its timeout written down.
  for (const s of config.streams) for (const i of s.inputs) expect(i.timeout_s).toBe(5);
  // Values equal to their default stay written too (they used to vanish on the next save).
  expect(config.settings.flush_ms).toBe(5);
  expect(config.settings.udp_flush_ms).toBe(4);
  // A second pin has nothing to do: what was written stays written and is not filled again.
  await card.getByRole('button', { name: 'Pin all defaults' }).click();
  await expect(page.getByText(/^Nothing to pin/)).toBeVisible();
});

test('the review of a pin can be cancelled without writing', async ({ page }) => {
  await login(page, 'admin');
  // The pins above wrote every default of the access settings (pinning also creates the sections the
  // file left out): leave one empty again, as somebody editing the file would.
  const revision = () => page.evaluate(async () => (await (await fetch('/api/v1/config')).json()).data.status.revision as string);
  const start = await revision();
  const edited = configInFile();
  delete edited.auth.remember_days;
  writeFileSync(CONFIG, `${JSON.stringify(edited, null, 2)}\n`);
  await expect.poll(revision, { timeout: 20_000 }).not.toBe(start);
  const before = JSON.stringify(configInFile());
  await page.goto('/#/settings/access');
  await page.getByRole('button', { name: 'Pin defaults' }).click();
  await expect(page.getByText(/filled with (their|its) default/)).toBeVisible();
  await page.getByRole('button', { name: 'Revert' }).click();
  expect(JSON.stringify(configInFile())).toBe(before);
});
