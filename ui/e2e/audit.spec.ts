// The audit log page (Config > Audit log): the list, the filters, the expandable diff and the
// administrators-only access, against a real `gammity run`. Records are written into the data
// directory of the test server before the page opens (the server reads the files on every
// request); the login of the test itself adds a real `auth.login` record.

import { expect, test, type Page } from './test';
import { RUN_DIR } from './worker';
import { appendFileSync, mkdirSync } from 'node:fs';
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

/** Three records of today, newest last, in this month's file. */
function seedAudit() {
  const dir = join(RUN_DIR, 'data', 'audit');
  mkdirSync(dir, { recursive: true });
  const now = Date.now();
  const at = (minutesAgo: number) => new Date(now - minutesAgo * 60_000).toISOString();
  const lines = [
    {
      time: at(30),
      actor: 'file',
      action: 'config.reload',
      revision_after: 'aaaabbbbccccdddd',
      changes: [{ path: 'settings.update_check', before: true, after: false }],
      result: 'ok',
    },
    {
      time: at(20),
      actor: 'user',
      actor_name: 'e2e-ann',
      role: 'admin',
      ip: '198.51.100.7',
      action: 'user.password',
      target: 'e2e-nina',
      revision_before: '1111222233334444',
      revision_after: '5555666677778888',
      changes: [{ path: 'users[e2e-nina].password_hash', before: '***', after: '***', changed: true }],
      result: 'ok',
    },
    {
      time: at(10),
      actor: 'token',
      actor_name: 'e2e-ci',
      role: 'operator',
      ip: '198.51.100.8',
      action: 'stream.update',
      target: 'e2e-news',
      revision_before: '5555666677778888',
      revision_after: '9999aaaabbbbcccc',
      changes: [
        { path: 'streams[e2e-news].name', before: 'News', after: 'News 24' },
        { path: 'streams[e2e-news].tags', after: ['live'] },
        { path: 'streams[e2e-news].outputs[ts]', before: { id: 'ts', type: 'http_ts' } },
      ],
      result: 'ok',
    },
  ];
  appendFileSync(join(dir, `${new Date().toISOString().slice(0, 7)}.jsonl`), `${lines.map((l) => JSON.stringify(l)).join('\n')}\n`);
}

test('audit log: list, filter and open the diff of a record', async ({ page }) => {
  seedAudit();
  await login(page, 'admin');
  await page.goto('/#/settings/backup/audit');
  await expect(page.getByRole('heading', { name: 'Audit log' })).toBeVisible();
  // It is a tab of Backup & history.
  await expect(page.getByRole('navigation', { name: 'Backup and history sections' }).getByRole('link', { name: 'Audit log' })).toHaveAttribute('aria-current', 'page');

  const rows = page.getByRole('region', { name: 'Audit records' });
  // The seeded records, newest first, and the login of this test.
  await expect(rows.getByText('stream.update')).toBeVisible();
  await expect(rows.getByText('user.password')).toBeVisible();
  await expect(rows.getByText('config.reload')).toBeVisible();
  await expect(rows.getByText('auth.login').first()).toBeVisible();
  await expect(rows.getByText('e2e-ci')).toBeVisible();

  // Open the diff of the stream update.
  await rows.getByRole('button', { name: 'Details of stream.update' }).click();
  const diff = rows.getByRole('table', { name: 'Changes of stream.update' });
  await expect(diff.getByText('streams[e2e-news].name')).toBeVisible();
  await expect(diff.getByText('"News 24"')).toBeVisible();
  await expect(diff.getByText('(not set)')).toBeVisible();
  await expect(diff.getByText('(removed)')).toBeVisible();

  // A secret that changed shows the marker, not a value.
  await rows.getByRole('button', { name: 'Details of user.password' }).click();
  const secret = rows.getByRole('table', { name: 'Changes of user.password' });
  await expect(secret.getByText('secret changed')).toBeVisible();
  await expect(secret.getByText('hidden')).toBeVisible();

  // Filter by action prefix and by target.
  await page.getByLabel('Action', { exact: true }).fill('stream');
  await expect(rows.getByText('stream.update')).toBeVisible();
  await expect(rows.getByText('user.password')).toHaveCount(0);
  await page.getByLabel('Action', { exact: true }).fill('');
  await page.getByLabel('Target', { exact: true }).fill('nina');
  await expect(rows.getByText('user.password')).toBeVisible();
  await expect(rows.getByText('stream.update')).toHaveCount(0);
  await page.getByRole('button', { name: 'Clear filters' }).click();
  await expect(rows.getByText('stream.update')).toBeVisible();

  // Filter by who.
  await page.getByLabel('Who', { exact: true }).selectOption('file');
  await expect(rows.getByText('config.reload')).toBeVisible();
  await expect(rows.getByText('stream.update')).toHaveCount(0);

  // A range in the past matches nothing.
  await page.getByRole('button', { name: 'Clear filters' }).click();
  await page.getByLabel('From date').fill('2000-01-01');
  await page.getByLabel('To date').fill('2000-01-02');
  await expect(rows.getByText('Nothing matches these filters.')).toBeVisible();
});

test('audit log: only administrators have the tab and the data', async ({ page }) => {
  await login(page, 'operator');
  await page.goto('/#/settings/backup');
  await expect(page.getByRole('navigation', { name: 'Backup and history sections' })).toBeVisible();
  await expect(page.getByRole('navigation', { name: 'Backup and history sections' }).getByRole('link', { name: 'Audit log' })).toHaveCount(0);
  // Straight to the address: the page says so and the server refuses the data.
  await page.goto('/#/settings/backup/audit');
  await expect(page.getByText('only shown to administrators')).toBeVisible();
  const status = await page.evaluate(async () => (await fetch('/api/v1/audit')).status);
  expect(status).toBe(403);
});
