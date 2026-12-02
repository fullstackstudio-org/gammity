// The DVR in the dashboard (task 10.2): the DVR column of the stream table (state, fill and depth
// of the archive, or "No archive"), the Recording group in the Advanced section of a stream's
// Overview (state, ranges, size, the schema form; the old /dvr address opens it) and, for
// administrators only, deleting the archive up to a time. Against a real
// `gammity run` whose stream `second` records into an archive (see e2e/serve.mjs).

import { expect, test, type Page } from '@playwright/test';
import { openAdvanced } from './helpers';

const PASSWORD = 'e2e-password-1';

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

test('the stream table has a DVR column: the archive of a recording stream, muted text for the rest', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/streams');
  await page.getByRole('button', { name: 'List', exact: true }).click();
  // The detailed list shows the DVR column by default: state, fill of the retention and depth.
  await expect(page.getByRole('columnheader', { name: 'DVR' })).toBeVisible();
  const recording = page.locator('tbody tr.row', { hasText: 'Second channel' });
  await expect(recording.locator('[data-dvr="recording"]')).toBeVisible({ timeout: 30_000 });
  await expect(recording.getByText(/Depth/)).toBeVisible({ timeout: 30_000 });
  await expect(recording.getByRole('meter', { name: 'Archive filled' })).toBeVisible();
  await expect(recording.getByText('of 1 h', { exact: true })).toBeVisible();
  // The other streams (earlier tests renamed some) have no DVR section.
  await expect(page.locator('tbody tr.row').getByText('No archive').first()).toBeVisible();
  await expect(recording.getByText('No archive')).toHaveCount(0);

  // In the compact list DVR is one of the optional columns (Columns menu), off by default.
  await page.getByRole('button', { name: 'Compact list' }).click();
  await expect(page.getByRole('columnheader', { name: 'DVR' })).toHaveCount(0);
  await page.getByRole('button', { name: /^Columns/ }).click();
  await page.getByRole('checkbox', { name: 'DVR' }).check();
  await expect(page.getByRole('columnheader', { name: 'DVR' })).toBeVisible();
  await expect(recording.getByText(/Archive from/)).toBeVisible({ timeout: 30_000 });
  await expect(page.locator('tbody tr.row').getByText('Archive disabled').first()).toBeVisible();
  await page.getByRole('checkbox', { name: 'DVR' }).uncheck();
  await page.getByRole('button', { name: 'List', exact: true }).click();
});

test('Overview > Advanced shows the archive and the recording settings', async ({ page }) => {
  await login(page, 'operator');
  await page.goto('/#/streams/second/dvr');
  await expect(page).toHaveURL(/#\/streams\/second$/);
  await openAdvanced(page);
  await expect(page.getByRole('region', { name: /DVR archive of/ })).toBeVisible();
  await expect(page.locator('[data-dvr-state="recording"]')).toBeVisible({ timeout: 30_000 });
  // The way on to the Archive tab appears once some segments are written.
  await expect(page.getByTestId('open-archive')).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText('Size on disk')).toBeVisible();
  await expect(page.getByText('Dropped segments')).toBeVisible();
  // The settings form comes from the schema: retention is set.
  await expect(page.getByRole('heading', { name: 'Recording' })).toBeVisible();
  const form = page.getByRole('group', { name: 'Record this stream (DVR)' });
  await expect(form).toBeVisible();
  await expect(form).toContainText(/Retention h\s*1/);
  // Trimming is on the Archive tab, for administrators only.
  await expect(page.getByRole('button', { name: 'Delete before…' })).toHaveCount(0);
  await page.getByTestId('open-archive').click();
  await expect(page).toHaveURL(/#\/streams\/second\/archive$/);
  await expect(page.getByTestId('archive-tab')).toBeVisible();
  await expect(page.getByText('Delete recordings')).toHaveCount(0);
  // A stream without DVR has the group too, with the form to turn it on.
  await page.goto('/#/streams/demo/dvr');
  await openAdvanced(page);
  await expect(page.getByRole('heading', { name: 'Recording' })).toBeVisible();
  await expect(page.getByRole('region', { name: /DVR archive of/ })).toBeVisible();
});

test('administrators delete the archive up to a time', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/second/archive');
  await expect(page.getByTestId('archive-timeline')).toBeVisible({ timeout: 30_000 });
  await page.getByText('Delete recordings').click();
  const del = page.getByRole('button', { name: 'Delete before…' });
  // Nothing to delete without a time.
  await expect(del).toBeDisabled();
  await page.locator('details', { hasText: 'Delete recordings' }).getByRole('button', { name: 'Now', exact: true }).click();
  await expect(del).toBeEnabled();
  await del.click();
  await page.getByRole('button', { name: 'Yes' }).click();
  // The answer comes as a message; the files being written stay, so there may be nothing to delete.
  await expect(page.getByText(/Nothing of Second channel to delete|Deleted \d+ recording file/)).toBeVisible();
});
