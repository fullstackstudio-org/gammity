// The Sessions overview: the summary bar, groups per client, the details of a session, and closing
// sessions behind a confirmation that is always in view (one session, or all that are ticked), at a
// desktop and at a phone width. Viewers on loopback stand in for the callers; the `client` query
// parameter names them (a claimed name), so no config has to change.
import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import { login } from './helpers';

const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);

function viewer(stream: string, query: string): Promise<http.ClientRequest> {
  return new Promise((resolve) => {
    const request = http.get(`http://127.0.0.1:${port}/play/${stream}${query}`, (res) => {
      res.on('data', () => undefined);
      res.on('error', () => undefined);
      resolve(request);
    });
    request.on('error', () => undefined);
  });
}

async function inViewport(page: Page, selector: string) {
  const box = await page.locator(selector).first().boundingBox();
  const size = page.viewportSize();
  expect(box).not.toBeNull();
  expect(box!.x).toBeGreaterThanOrEqual(0);
  expect(box!.y).toBeGreaterThanOrEqual(0);
  expect(box!.x + box!.width).toBeLessThanOrEqual(size!.width);
  expect(box!.y + box!.height).toBeLessThanOrEqual(size!.height);
}

async function noSideways(page: Page) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
}

test('sessions: groups per client, details, and a confirmation that stays in view', async ({ page }) => {
  const requests = await Promise.all([
    viewer('demo', '?client=transcoder99'),
    viewer('second', '?client=transcoder99'),
    viewer('demo', '?client=transcoder80'),
    viewer('demo', ''),
  ]);
  try {
    await login(page, 'operator');
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto('/#/sessions');
    const rows = page.locator('tbody tr.row');
    await expect(rows).toHaveCount(4, { timeout: 20_000 });

    // Key figures of the whole server, then a chip per named client, with its streams.
    const strip = page.getByRole('region', { name: 'Summary' });
    await expect(strip).toContainText('Viewers now');
    await expect(strip).toContainText('Going out');
    await expect(strip).toContainText('Sessions, 24 h');
    await expect(strip).toContainText('Average watch time');
    await expect(strip).toContainText('Top protocol');
    await expect(strip).toContainText('Top client');
    await expect(strip.locator('.fig').first().locator('strong')).toHaveText('4');
    await expect(page.locator('p.status')).toContainText('4 viewers on 2 streams');
    const chip = page.getByRole('button', { name: /^transcoder99/ });
    await expect(chip).toContainText('2 streams');
    await expect(page.getByRole('button', { name: /^transcoder80/ })).toContainText('1 stream');
    // Groups: named clients first (claimed ones marked), the bare address last.
    const heads = page.locator('tr.grp');
    await expect(heads).toHaveCount(3);
    await expect(heads.nth(0)).toContainText('transcoder80');
    await expect(heads.nth(1)).toContainText('transcoder99');
    await expect(heads.nth(1)).toContainText('(claimed)');
    await expect(heads.nth(1)).toContainText('2 sessions');
    await expect(heads.nth(2)).toContainText('127.0.0.1');
    await noSideways(page);
    await page.screenshot({ path: 'e2e/.run/sessions-1440.png', fullPage: true });

    // A group folds away; its rows are not listed, and not part of "select all".
    await page.getByRole('button', { name: 'Fold transcoder99' }).click();
    await expect(rows).toHaveCount(2);
    await page.getByRole('button', { name: 'Unfold transcoder99' }).click();
    await expect(rows).toHaveCount(4);

    // The details of one session hold what the columns leave out.
    await rows.first().getByRole('button', { name: /^Details of session/ }).click();
    const details = page.getByRole('dialog', { name: 'Session details' });
    await expect(details).toBeVisible();
    await expect(details).toContainText('Address');
    await expect(details).toContainText('127.0.0.1');
    await expect(details).toContainText('Claimed name');
    await details.getByRole('button', { name: 'Done' }).click();
    await expect(details).toBeHidden();

    // Closing one session asks first, names it, and the dialog is in view; Cancel closes nothing.
    const mine = page.locator('tr.row').filter({ hasText: 'Second channel' });
    await mine.getByRole('button', { name: /^Close session/ }).click();
    const dialog = page.getByRole('dialog', { name: /^Close the Second channel session of transcoder99 \(claimed\) \(127\.0\.0\.1\)\?/ });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText('The client is disconnected and may reconnect.');
    await inViewport(page, 'dialog[open]');
    await dialog.getByRole('button', { name: 'Cancel' }).click();
    await expect(dialog).toBeHidden();
    await expect(rows).toHaveCount(4);
    await mine.getByRole('button', { name: /^Close session/ }).click();
    await dialog.getByRole('button', { name: 'Close session' }).click();
    await expect(page.getByText('Session closed.')).toBeVisible();
    await expect(rows).toHaveCount(3);

    // Close what is ticked, with one confirmation.
    await page.getByRole('checkbox', { name: 'Select all sessions of transcoder99' }).check();
    await page.getByRole('checkbox', { name: 'Select all sessions of transcoder80' }).check();
    const bar = page.getByRole('region', { name: 'Actions for the selection' });
    await expect(bar).toContainText('2 sessions selected');
    await bar.getByRole('button', { name: 'Close 2 sessions…' }).click();
    const many = page.getByRole('dialog', { name: 'Close 2 sessions?' });
    await expect(many).toBeVisible();
    await inViewport(page, 'dialog[open]');
    await many.getByRole('button', { name: 'Close 2 sessions' }).click();
    await expect(page.getByText('2 sessions closed.')).toBeVisible();
    await expect(rows).toHaveCount(1);
  } finally {
    for (const r of requests) r.destroy();
  }
});

test('sessions: a phone gets cards, nothing runs off the side, and the confirmation fits', async ({ page }) => {
  const requests = await Promise.all([viewer('demo', '?client=transcoder99'), viewer('second', '?client=transcoder99')]);
  try {
    await login(page, 'operator');
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto('/#/sessions');
    await expect(page.locator('tbody tr.row')).toHaveCount(2, { timeout: 20_000 });
    await noSideways(page);
    await page.screenshot({ path: 'e2e/.run/sessions-390.png', fullPage: true });
    await page.locator('tr.row').first().getByRole('button', { name: /^Close session/ }).click();
    await expect(page.getByRole('dialog')).toBeVisible();
    await inViewport(page, 'dialog[open]');
    await page.screenshot({ path: 'e2e/.run/sessions-390-confirm.png' });
    await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();
  } finally {
    for (const r of requests) r.destroy();
  }
});

test('sessions: an observer sees the list but no way to close anything', async ({ page }) => {
  const request = await viewer('demo', '?client=transcoder99');
  try {
    await login(page, 'observer');
    await page.goto('/#/sessions');
    await expect(page.locator('tbody tr.row')).toHaveCount(1, { timeout: 20_000 });
    await expect(page.getByRole('button', { name: /^Close session/ })).toHaveCount(0);
    await expect(page.getByRole('checkbox', { name: /^Select/ })).toHaveCount(0);
  } finally {
    request.destroy();
  }
});
