// Settings > Tools > Import: paste an Astra config, read the report and the preview, add it to the
// running config through the review dialog and find it in the config file.
import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const CONFIG = join(here, '.run', 'config.json');
const FIXTURE_TS = join(here, '..', '..', 'tests', 'fixtures', 'h264_aac_spts.ts');
const PASSWORD = 'e2e-password-1';

function configInFile(): Record<string, any> {
  return JSON.parse(readFileSync(CONFIG, 'utf8'));
}

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

// Synthetic Astra 5 config: one stream whose id collides with the running "demo" stream, one new
// stream with a backup input, an MPTS stream (not converted), a softcam that is turned off and a user.
const ASTRA = JSON.stringify(
  {
    softcam: [{ id: 'cam1', name: 'Card server', type: 'newcamd', host: '198.51.100.7', port: '15000', user: 'u', pass: 'p', enable: false }],
    users: { viewer: { type: 2, cipher: '00000000000000000000000000000000', enable: true } },
    make_stream: [
      { id: 'demo', name: 'Imported demo', type: 'spts', input: [`file://${FIXTURE_TS}`] },
      {
        id: 'astra-news',
        name: 'Astra News',
        type: 'spts',
        backup_type: 'active',
        backup_return_delay: '30',
        input: [`file://${FIXTURE_TS}#set_pnr=5`, `file://${FIXTURE_TS}#set_pnr=5`],
        output: ['udp://127.0.0.1:19876#ttl=1'],
      },
      { id: 'mux', name: 'Multiplex', type: 'mpts', input: ['udp://239.255.0.1:1234'] },
    ],
    gid: 1,
  },
  null,
  2,
);

test('import an Astra config: report, preview, add with rename, review and save', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/import');
  await expect(page.getByRole('heading', { name: 'Import from Astra' })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Import', exact: true })).toHaveAttribute('aria-current', 'page');
  await expect(page.getByRole('note')).toContainText('sent only to this gammity server');

  await page.getByRole('textbox', { name: 'Astra configuration' }).fill(ASTRA);
  await page.getByRole('button', { name: 'Convert' }).click();

  // The report, grouped by severity.
  const report = page.locator('[data-section="report"]');
  await expect(report.locator('[data-severity="unsupported"]')).toContainText('MPTS streams are not converted');
  await expect(report.locator('[data-severity="warning"]')).toContainText('user `viewer` is created disabled');
  await expect(report.locator('[data-count="unsupported"] .n')).toHaveText('1');

  // The preview of what would be added.
  const streams = page.locator('[data-table="streams"]');
  await expect(streams.getByRole('row')).toHaveCount(3);
  await expect(streams).toContainText('Astra News');
  await expect(page.locator('[data-table="softcams"]')).toContainText('198.51.100.7:15000');

  // Add to the running config; the colliding id is renamed.
  await page.getByLabel('Add to current config').check();
  await page.getByLabel(/Rename the imported one/).check();
  await page.getByRole('button', { name: 'Review and save' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('astra-news');
  await expect(dialog).toContainText('added as `demo-2`');
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText(/^Imported configuration saved/).last()).toBeVisible();

  await expect
    .poll(() => (configInFile().streams as { id: string }[]).map((s) => s.id))
    .toEqual(expect.arrayContaining(['demo', 'demo-2', 'astra-news']));
  const file = configInFile();
  const news = (file.streams as any[]).find((s) => s.id === 'astra-news');
  expect(news.inputs).toHaveLength(2);
  expect(news.processing.set_pnr).toBe(5);
  expect(news.backup.return_after_s).toBe(30);
  const viewer = (file.users as any[]).find((u) => u.name === 'viewer');
  expect(viewer.enabled).toBe(false);
  // The existing users keep their real password hashes (they were sent back as "***").
  expect((file.users as any[]).find((u) => u.name === 'admin').password_hash).toMatch(/^\$argon2id\$/);
  expect(file.softcam[0].id).toBe('cam1');
});

test('the import page is for administrators only', async ({ page }) => {
  await login(page, 'operator');
  await page.goto('/#/settings');
  await expect(page.getByRole('link', { name: 'Import', exact: true })).toHaveCount(0);
});
