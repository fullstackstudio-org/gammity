// Settings, Alerts: the alert rules block. A rule is added through the wizard (from a template),
// shows as a row with its sentence, is turned off and removed again; the config file follows.
import { expect, test } from '@playwright/test';
import { configInFile, login } from './helpers';

const rulesInFile = (): { id: string; metric: string; threshold?: number; enabled?: boolean }[] => configInFile().monitoring?.rules ?? [];

test('alert rules: add from a template, turn off, remove', async ({ page }) => {
  test.setTimeout(90_000);
  await login(page, 'admin');
  await page.goto('/#/settings/alerts');
  const block = page.locator('[data-block="alert-rules"]');
  await expect(block.getByText('Alert rules', { exact: true })).toBeVisible();

  await block.getByRole('button', { name: 'Add rule' }).first().click();
  const wizard = page.getByRole('dialog', { name: 'Add alert rule' });
  await wizard.getByRole('radio', { name: /Input bit rate too low/ }).click();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByLabel('Limit').fill('1500');
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByRole('button', { name: 'Add rule' }).click();

  const row = block.locator('[data-rule="low-bitrate"]');
  await expect(row).toContainText('Input bit rate below 1500 kbit/s for 30 s');
  await expect(row).toContainText('critical');
  expect(rulesInFile().find((r) => r.id === 'low-bitrate')).toMatchObject({ metric: 'input_bitrate_kbps', threshold: 1500 });

  await row.getByRole('button', { name: 'Turn off' }).click();
  await expect(row.getByRole('button', { name: 'Turn on' })).toBeVisible();
  expect(rulesInFile().find((r) => r.id === 'low-bitrate')?.enabled).toBe(false);

  await row.getByRole('button', { name: 'Remove rule low-bitrate' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Remove' }).click();
  await expect(row).toHaveCount(0);
  expect(rulesInFile().find((r) => r.id === 'low-bitrate')).toBeUndefined();
});
