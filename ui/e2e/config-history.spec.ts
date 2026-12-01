// The config versions page (Config > Versions): the list, the diff against the running config,
// restoring a version through the review dialog, the link from the audit log and the
// administrators-only access, against a real `gammity run`.

import { expect, test, type Page } from '@playwright/test';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const configFile = join(here, '.run', 'config.json');
const PASSWORD = 'e2e-password-1';

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

const versions = (page: Page) =>
  page.evaluate(async () => (await (await fetch('/api/v1/config/history')).json()).data.versions as { source: string; current: boolean }[]);

test('config versions: compare with the running config and restore a version', async ({ page }) => {
  await login(page, 'admin');
  // Somebody edits the file by hand: gammity loads it and keeps it as a version.
  const config = JSON.parse(readFileSync(configFile, 'utf8'));
  expect(config.streams[0].name).toBe('Demo channel');
  config.streams[0].name = 'Renamed by hand';
  writeFileSync(configFile, `${JSON.stringify(config, null, 2)}\n`);
  await expect.poll(async () => (await versions(page)).some((v) => v.source === 'file' && v.current), { timeout: 15_000 }).toBe(true);

  await page.goto('/#/settings/backup/versions');
  await expect(page.getByRole('heading', { name: 'Config versions' })).toBeVisible();
  // It is a tab of Backup & history.
  await expect(page.getByRole('navigation', { name: 'Backup and history sections' }).getByRole('link', { name: 'Versions' })).toHaveAttribute('aria-current', 'page');

  const table = page.getByRole('region', { name: 'Config versions' });
  const fileRow = table.getByRole('row').filter({ hasText: 'File edit' }).first();
  await expect(fileRow.getByText('Running')).toBeVisible();
  const startRow = table.getByRole('row').filter({ hasText: 'Start' }).first();
  await expect(startRow).toBeVisible();

  // The first version differs from the running config by the name that was edited.
  await startRow.getByRole('button', { name: /Details of the version/ }).click();
  const diff = table.getByRole('group', { name: 'Changes if this version were restored' });
  await expect(diff).toContainText('Renamed by hand');
  await expect(diff).toContainText('Demo channel');
  await expect(table.getByRole('button', { name: 'Restore this version' })).toBeEnabled();

  // The running version cannot be restored.
  await startRow.getByRole('button', { name: /Details of the version/ }).click();
  await fileRow.getByRole('button', { name: /Details of the version/ }).click();
  await expect(table.getByRole('button', { name: 'Restore this version' })).toBeDisabled();
  await table.getByLabel('Compare with').selectOption('previous');
  await expect(table.getByRole('group', { name: /Changes this version made/ })).toContainText('Renamed by hand');
  await fileRow.getByRole('button', { name: /Details of the version/ }).click();

  // Restore the first version through the review dialog.
  await startRow.getByRole('button', { name: /Details of the version/ }).click();
  await table.getByRole('button', { name: 'Restore this version' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('Demo channel');
  await dialog.getByRole('button', { name: /^Restore/ }).click();
  await expect(page.getByText('Version restored')).toBeVisible();

  // The file has the name again, and the restore is a version of its own, now the running one.
  expect(JSON.parse(readFileSync(configFile, 'utf8')).streams[0].name).toBe('Demo channel');
  const restoreRow = table.getByRole('row').filter({ hasText: 'Restore' }).first();
  await expect(restoreRow.getByText('Running')).toBeVisible();
  await expect(fileRow.getByText('Running')).toHaveCount(0);
  const list = await versions(page);
  expect(list[0]).toMatchObject({ source: 'restore', current: true });
});

test('config versions: the audit log links a revision to its version', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/backup/audit');
  const rows = page.getByRole('region', { name: 'Audit records' });
  await rows.getByRole('button', { name: 'Details of config.restore' }).first().click();
  const link = rows.getByRole('link', { name: /^Version / }).last();
  await expect(link).toBeVisible();
  await link.click();
  // The versions page opens with that version expanded.
  await expect(page.getByRole('heading', { name: 'Config versions' })).toBeVisible();
  await expect(page.getByRole('region', { name: 'Config versions' }).getByRole('button', { name: 'Restore this version' })).toBeVisible();
});

test('config versions: only administrators have the tab and the data', async ({ page }) => {
  await login(page, 'operator');
  await page.goto('/#/settings/backup');
  const tabs = page.getByRole('navigation', { name: 'Backup and history sections' });
  await expect(tabs).toBeVisible();
  await expect(tabs.getByRole('link', { name: 'Versions' })).toHaveCount(0);
  await page.goto('/#/settings/backup/versions');
  await expect(page.getByText('only shown to administrators')).toBeVisible();
  const status = await page.evaluate(async () => (await fetch('/api/v1/config/history')).status);
  expect(status).toBe(403);
});
