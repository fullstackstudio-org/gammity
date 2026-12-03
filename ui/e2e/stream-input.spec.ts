// "Another stream" as the input of a stream: the Add input wizard offers the streams of this
// server (not the stream itself), builds a `stream` input with a sensible id, the row shows the
// source stream by name as a link, and the drawer picks the stream from a select. Nothing is saved
// (a `stream` input is checked by the server on save): the specs only look at the draft.
import { expect, test } from '@playwright/test';
import { login, streamsInFile, unsavedBar } from './helpers';

test('Add input offers the other streams of this server and adds a stream input', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/second/inputs');
  await expect(page.getByRole('button', { name: /^Edit input main/ })).toBeVisible();
  await page.getByRole('button', { name: 'Add input', exact: true }).first().click();
  const add = page.getByRole('dialog', { name: 'Add input' });
  await add.getByRole('radio', { name: /^Another stream/ }).click();
  await expect(add.getByText('Which stream should it take?')).toBeVisible();

  // On this server: the other streams, never the stream itself.
  const local = add.getByRole('group', { name: 'Streams of this server' });
  await expect(local.getByRole('button', { name: /lazy/ })).toBeVisible();
  await expect(local.getByRole('button', { name: /(^|\s)demo(\s|$)/ })).toBeVisible();
  await expect(local.getByRole('button', { name: /second/ })).toHaveCount(0);
  await add.getByRole('searchbox', { name: 'Search streams' }).fill('lazy');
  await expect(local.getByRole('button')).toHaveCount(1);
  await local.getByRole('button', { name: /lazy/ }).click();

  // The other tab is the listing of the other servers; back again keeps the list.
  await add.getByRole('tab', { name: /In the cluster/ }).click();
  await expect(add.getByRole('button', { name: 'Next' })).toBeDisabled();
  await add.getByRole('tab', { name: 'On this server' }).click();
  await add.getByRole('searchbox', { name: 'Search streams' }).fill('');
  await add.getByRole('group', { name: 'Streams of this server' }).getByRole('button', { name: /lazy/ }).click();

  await add.getByRole('button', { name: 'Next' }).click();
  await expect(add.getByLabel('Name')).toHaveCount(0);
  await add.getByRole('button', { name: 'Add input' }).click();

  // The row: type Stream, the source stream by name, linked.
  const row = page.getByRole('listitem').filter({ has: page.getByRole('button', { name: 'Edit input 1' }) });
  await expect(row).toContainText('Stream');
  const link = row.getByRole('link', { name: 'Lazy channel' });
  await expect(link).toHaveAttribute('href', '#/streams/lazy');
  await expect(unsavedBar(page)).toContainText('1 unsaved change');
  expect(streamsInFile().find((s) => s.id === 'second')?.inputs).toHaveLength(1);

  // Its drawer: the type select offers it and the stream is a select of the other streams.
  await page.getByRole('button', { name: 'Edit input 1' }).click();
  const drawer = page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });
  await expect(drawer.getByRole('combobox', { name: 'Type of input' })).toHaveValue(/stream/i);
  const pick = drawer.getByRole('combobox', { name: 'Stream to take' });
  await expect(pick).toBeVisible();
  await expect(pick).toHaveValue(/Lazy channel|lazy/);
});

test('the source forms of the Add input wizard are one column with help lines; SRT mode is a segmented control', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/second/inputs');
  await page.getByRole('button', { name: 'Add input', exact: true }).first().click();
  const add = page.getByRole('dialog', { name: 'Add input' });
  await expect(add.getByRole('radio', { name: /^Another stream/ }).locator('img')).toBeVisible();
  await expect(add.getByRole('radio', { name: /^External gammity/ })).toBeVisible();
  await add.getByRole('radio', { name: /^SRT/ }).click();
  const mode = add.getByRole('group', { name: 'Mode' });
  await expect(mode.getByRole('button', { name: 'Caller' })).toHaveAttribute('aria-pressed', 'true');
  await mode.getByRole('button', { name: 'Listener' }).click();
  await expect(add.getByText('the sender connects to gammity')).toBeVisible();
  // One field per row: the mode select is gone and Next waits for the required port.
  await expect(add.locator('select')).toHaveCount(0);
  await expect(add.getByRole('button', { name: 'Next' })).toBeDisabled();
  await add.getByLabel('Port').fill('9000');
  await expect(add.getByRole('button', { name: 'Next' })).toBeEnabled();
});
