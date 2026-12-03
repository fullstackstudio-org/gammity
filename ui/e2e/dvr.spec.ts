// The DVR in the dashboard (task 10.2): the DVR column of the stream table (state, fill and depth
// of the archive, or "No archive"), the DVR tab of a stream (the recording settings as form sections, then the archive; the old
// /archive address opens it) and, for
// administrators only, deleting the archive up to a time. Against a real
// `gammity run` whose stream `second` records into an archive (see e2e/serve.mjs).

import { expect, test, type Page } from '@playwright/test';
import { unsavedBar } from './helpers';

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

test('the DVR tab shows the recording settings and the archive', async ({ page }) => {
  await login(page, 'operator');
  // The old address of the archive tab opens the DVR tab; Overview no longer has recording settings.
  await page.goto('/#/streams/second/archive');
  await expect(page).toHaveURL(/#\/streams\/second\/dvr$/);
  await expect(page.getByRole('navigation', { name: 'Stream sections' }).getByRole('link', { name: 'DVR' })).toHaveAttribute('aria-current', 'page');
  // The settings are form sections: recording is on, the depth is one hour, the storage is the server's.
  await expect(page.getByRole('checkbox', { name: 'Record this stream (DVR)' })).toBeChecked();
  await expect(page.getByRole('heading', { name: 'Archive depth' })).toBeVisible();
  // An operator reads the settings as plain values.
  await expect(page.getByRole('region', { name: 'Archive depth' })).toContainText(/Archive depth\s*1/);
  await expect(page.getByRole('heading', { name: 'Storage' })).toBeVisible();
  await expect(page.locator('[data-setting="dvr_storage"]')).toContainText('Free space kept');
  await expect(page.getByRole('heading', { name: 'Catch-up' })).toBeVisible();
  // The archive follows: state, size and the dropped segments.
  await expect(page.getByRole('region', { name: /State of the archive of/ })).toBeVisible({ timeout: 30_000 });
  await expect(page.locator('[data-dvr-state="recording"]')).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText('Size on disk')).toBeVisible();
  await expect(page.getByText('Dropped segments')).toBeVisible();
  // Trimming is for administrators only.
  await expect(page.getByText('Delete recordings')).toHaveCount(0);
  await page.goto('/#/streams/second');
  await expect(page.getByRole('region', { name: /DVR archive of/ })).toHaveCount(0);
  // A stream without DVR has the tab too, with the switch to turn it on.
  await page.goto('/#/streams/demo/dvr');
  await expect(page.getByRole('checkbox', { name: 'Record this stream (DVR)' })).not.toBeChecked();
  await expect(page.getByText('This stream is not recorded.')).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Archive depth' })).toHaveCount(0);
});

test('turning recording on in the DVR tab starts a section with a day of archive; turning it off again leaves nothing', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/dvr');
  const record = page.getByRole('checkbox', { name: 'Record this stream (DVR)' });
  await record.check();
  await expect(page.getByRole('spinbutton', { name: 'Archive depth' })).toHaveValue('24');
  await expect(page.getByRole('navigation', { name: 'Stream sections' }).getByRole('link', { name: /^DVR/ }).getByRole('img', { name: 'unsaved changes' })).toBeVisible();
  await record.uncheck();
  await expect(page.getByRole('heading', { name: 'Archive depth' })).toHaveCount(0);
  await expect(unsavedBar(page)).not.toContainText('unsaved change');
});

test('administrators delete the archive up to a time', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/second/dvr');
  await expect(page.getByTestId('archive-timeline')).toBeVisible({ timeout: 30_000 });
  await page.getByText('Delete recordings').click();
  const del = page.getByRole('button', { name: 'Delete before…' });
  // Nothing to delete without a time.
  await expect(del).toBeDisabled();
  await page.locator('details', { hasText: 'Delete recordings' }).getByRole('button', { name: 'Now', exact: true }).click();
  await expect(del).toBeEnabled();
  await del.click();
  await page.locator('[data-confirm-action]').click();
  // The answer comes as a message; the files being written stay, so there may be nothing to delete.
  await expect(page.getByText(/Nothing of Second channel to delete|Deleted \d+ recording file/)).toBeVisible();
});
