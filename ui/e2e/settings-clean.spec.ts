// Merely viewing a Settings section never marks it as changed: every section is opened and left
// again through the Settings menu without the "Discard your unsaved changes?" question.
import { expect, test } from '@playwright/test';
import { login, settingsMenu } from './helpers';

const SECTIONS = ['general', 'network', 'defaults', 'dvb', 'epg', 'access', 'drm', 'link', 'alerts', 'storage', 'system', 'optimize', 'backup'];

test('opening a settings section and leaving it asks nothing', async ({ page }) => {
  await login(page, 'admin');
  const asked: string[] = [];
  page.on('dialog', (d) => {
    asked.push(`${page.url()}: ${d.message()}`);
    void d.dismiss();
  });
  for (let i = 0; i < SECTIONS.length; i++) {
    const key = SECTIONS[i];
    await page.goto(`/#/settings/${key}`);
    await expect(settingsMenu(page)).toBeVisible();
    // A form section has finished loading when it says whether it has changes.
    const status = page.getByText(/^(No changes\.|You have unsaved changes\.)$/);
    if (await status.count()) await expect(status.first()).toBeVisible();
    await page.waitForTimeout(400);
    await expect(page.getByText('You have unsaved changes.'), `section ${key} is dirty after opening`).toHaveCount(0);
    const next = SECTIONS[(i + 1) % SECTIONS.length];
    await settingsMenu(page).locator(`a[href="#/settings/${next}"]`).click();
    await expect(page).toHaveURL(new RegExp(`#/settings/${next}`));
    expect(asked, `leaving ${key} asked to discard changes`).toEqual([]);
  }
});

test('the cluster settings page is clean too', async ({ page }) => {
  await login(page, 'admin');
  const asked: string[] = [];
  page.on('dialog', (d) => {
    asked.push(d.message());
    void d.dismiss();
  });
  await page.goto('/#/cluster/settings');
  await page.waitForTimeout(800);
  await expect(page.getByText('You have unsaved changes.')).toHaveCount(0);
  expect(asked).toEqual([]);
});
