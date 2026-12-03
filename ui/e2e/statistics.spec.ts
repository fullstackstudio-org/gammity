// The viewing statistics page: the summary, the filters, the sessions list and the CSV
// download, against a real `gammity run`. The session records are written into the data
// directory of the test server before the page opens (the server reads the files on every
// request), so the numbers are known.

import { expect, test, type Page } from '@playwright/test';
import { appendFileSync, mkdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const PASSWORD = 'e2e-password-1';

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

/** Four sessions of two users, ended a few minutes ago, in today's file. */
function seedSessions() {
  const dir = join(here, '.run', 'data', 'sessions');
  mkdirSync(dir, { recursive: true });
  const now = Date.now();
  const rec = (
    n: number,
    stream: string,
    protocol: string,
    user: string,
    userAgent: string,
    minutesAgo: number,
    seconds: number,
    bytes: number,
  ) => {
    const ended = now - minutesAgo * 60_000;
    return JSON.stringify({
      id: `${ended - seconds * 1000}-${n}`,
      stream,
      output: protocol === 'hls' ? 'hls' : 'ts',
      protocol,
      user,
      ip: `198.51.100.${n}`,
      user_agent: userAgent,
      started_at: new Date(ended - seconds * 1000).toISOString(),
      ended_at: new Date(ended).toISOString(),
      duration_s: seconds,
      bytes,
      end_reason: protocol === 'hls' ? 'timeout' : 'client_closed',
    });
  };
  const lines = [
    rec(1, 'demo', 'http_ts', 'e2e-ann', 'VLC/3.0', 30, 120, 4_000_000),
    rec(2, 'demo', 'hls', 'e2e-ann', 'Safari', 20, 60, 1_000_000),
    rec(3, 'second', 'srt', 'e2e-bob', 'ffmpeg', 10, 30, 500_000),
    rec(4, 'second', 'http_ts', 'e2e-bob', "=cmd|' /C calc'!A0", 5, 10, 100_000),
  ];
  appendFileSync(join(dir, `${new Date().toISOString().slice(0, 10)}.jsonl`), `${lines.join('\n')}\n`);
}

// The key figures are a strip; each has its label above its value ("Sessions", "4").
const tile = (page: Page, name: string) =>
  page
    .getByLabel('Totals for the selected range')
    .locator('.fig')
    .filter({ has: page.locator('.label', { hasText: new RegExp(`^${name}$`) }) })
    .locator('.value strong');

/** The Filters popover: opens it when it is closed. */
async function filters(page: Page) {
  const button = page.getByRole('button', { name: /^Filters/ });
  if ((await button.getAttribute('aria-expanded')) !== 'true') await button.click();
  return page.getByRole('group', { name: 'Filters' });
}

test('statistics: open the tab, filter, group and download the CSV', async ({ page }) => {
  seedSessions();
  await login(page, 'admin');
  await page.goto('/#/sessions');
  await expect(page.getByRole('heading', { name: 'Sessions', exact: true })).toBeVisible();
  await page.getByRole('navigation', { name: 'Sessions sections' }).getByRole('link', { name: 'Statistics' }).click();
  await expect(page).toHaveURL(/#\/sessions\/statistics$/);
  // The rail keeps its place: Sessions is still the lit section.
  await expect(page.getByRole('navigation', { name: 'Main menu' }).getByRole('link', { name: 'Sessions', exact: true })).toHaveAttribute('aria-current', 'page');

  // Only the sessions of the two seeded users, so other tests cannot change the numbers.
  await (await filters(page)).getByLabel('User', { exact: true }).fill('e2e-ann,e2e-bob');
  await expect(tile(page, 'Sessions')).toHaveText('4');
  await expect(tile(page, 'Viewers')).toHaveText('2');
  await expect(tile(page, 'Watch time')).toHaveText('3');
  await expect(page.getByLabel('Totals for the selected range').locator('.unit', { hasText: 'min' }).first()).toBeVisible();
  await expect(tile(page, 'Peak concurrent')).toHaveText('1');

  // Group by stream instead of by day.
  const groupBy = page.getByRole('group', { name: 'Group by' });
  await groupBy.getByRole('button', { name: 'Day' }).click();
  await groupBy.getByRole('button', { name: 'Stream' }).click();
  const summary = page.getByRole('region', { name: 'Summary' });
  await expect(summary.getByRole('row', { name: /demo/ })).toContainText('2');
  await expect(summary.getByRole('row')).toHaveCount(3);
  // Sorting by sessions then by the stream name flips the order.
  await summary.getByRole('button', { name: /^Stream/ }).click();
  await expect(summary.getByRole('columnheader', { name: /Stream/ })).toHaveAttribute('aria-sort', 'ascending');
  await summary.getByRole('button', { name: /^Stream/ }).click();
  await expect(summary.getByRole('columnheader', { name: /Stream/ })).toHaveAttribute('aria-sort', 'descending');
  await expect(summary.getByRole('row').nth(1)).toContainText('second');

  // A protocol filter narrows the totals and the sessions list.
  await (await filters(page)).getByLabel('Protocol', { exact: true }).selectOption('hls');
  await expect(tile(page, 'Sessions')).toHaveText('1');
  const sessions = page.getByRole('region', { name: 'Sessions' });
  await expect(sessions.getByRole('row')).toHaveCount(2);
  await expect(sessions).toContainText('198.51.100.2');
  await expect(sessions).toContainText('Safari');
  await expect(sessions).toContainText('Idle timeout');
  await (await filters(page)).getByRole('button', { name: 'Clear filters' }).click();
  await expect(tile(page, 'Sessions')).not.toHaveText('1');

  // The CSV of the whole range: the formula in a player name is made plain text.
  await (await filters(page)).getByLabel('User', { exact: true }).fill('e2e-ann,e2e-bob');
  await expect(tile(page, 'Sessions')).toHaveText('4');
  const [download] = await Promise.all([
    page.waitForEvent('download'),
    page.getByRole('button', { name: 'Download CSV' }).click(),
  ]);
  expect(download.suggestedFilename()).toMatch(/^gammity-sessions-\d{8}-\d{8}\.csv$/);
  const csv = readFileSync(await download.path(), 'utf8');
  expect(csv.startsWith('id,stream,stream_name,output,protocol,user,ip,user_agent,')).toBe(true);
  expect(csv).toContain('e2e-ann');
  expect(csv).toContain('"\'=cmd|\' /C calc\'!A0"');
  expect(csv).not.toMatch(/,=cmd/);
});

test('statistics: an empty range is one empty state, not five empty components', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/sessions/statistics');
  await (await filters(page)).getByLabel('User', { exact: true }).fill('nobody-has-this-name');
  await expect(page.getByText('No sessions in this range.', { exact: true })).toHaveCount(1);
  await expect(page.getByLabel('Totals for the selected range')).toHaveCount(0);
  await expect(page.getByRole('region', { name: 'Summary' })).toHaveCount(0);
  await expect(page.getByRole('region', { name: 'Per day' })).toHaveCount(0);
});

test('statistics: an observer sees the numbers but no addresses and no export', async ({ browser }) => {
  seedSessions();
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, 'observer');
  await page.goto('/#/sessions/statistics');
  await (await filters(page)).getByLabel('User', { exact: true }).fill('e2e-ann,e2e-bob');
  await expect(tile(page, 'Sessions').first()).not.toHaveText('0');
  await expect(page.getByRole('button', { name: 'Download CSV' })).toHaveCount(0);
  await expect(page.getByRole('region', { name: 'Sessions' })).toHaveCount(0);
  await expect(page.getByText(/only shown to operators and administrators/)).toBeVisible();
  const body = await page.locator('main').innerText();
  expect(body).not.toContain('198.51.100');
  expect(body).not.toContain('VLC/3.0');
  // The API says the same.
  const raw = await page.evaluate(async () => (await fetch('/api/v1/stats/sessions')).status);
  expect(raw).toBe(403);
  const csv = await page.evaluate(async () => (await fetch('/api/v1/stats/export.csv')).status);
  expect(csv).toBe(403);
  await context.close();
});

test('statistics: the settings are in Settings, Storage & DVR', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/storage');
  const group = page.getByRole('region', { name: 'Session records', exact: true });
  await expect(group.getByRole('spinbutton', { name: 'Retention days' })).toBeVisible();
  await expect(group.getByRole('switch', { name: 'Record IP' })).toBeChecked();
  await expect(group.getByRole('switch', { name: 'Enabled' })).toBeChecked();
});
