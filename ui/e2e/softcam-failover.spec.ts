// Softcam failover in the descrambling editor (task 16.14): a primary softcam and ordered backups
// (searchable select, up and down buttons), the mode and the failover tunables under "More
// options". The global default in Settings > DVB & CAS is the place that sets the same list for
// every channel that follows it. The server is real; the config it returns holds three softcams
// and saving is mocked, so the real config file stays as it is.
import { expect, test } from '@playwright/test';
import { login } from './helpers';
import { pick } from './pick';

const envelope = (data: unknown) => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'r2' }) });

test('descrambling: a primary and backup softcams in order, parallel mode and the tunables', async ({ page }) => {
  const saved: { descramble?: Record<string, unknown> }[] = [];
  await page.route('**/api/v1/config', async (route) => {
    const method = route.request().method();
    if (method === 'PUT') {
      const body = route.request().postDataJSON() as { config?: { descramble?: Record<string, unknown> } };
      saved.push(body.config ?? (body as { descramble?: Record<string, unknown> }));
      return route.fulfill(envelope({ revision: 'r2' }));
    }
    if (method !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    const cam = (id: string, port: number) => ({ id, type: 'newcamd', host: `${id}.invalid`, port, user: 'u', password: 'p' });
    json.data.config.softcam = [cam('cam1', 15001), cam('cam2', 15002), cam('cam3', 15003)];
    json.data.config.descramble = { type: 'cam', cams: ['cam1'] };
    return route.fulfill({ response, json });
  });
  await page.route('**/api/v1/config/plan', (route) => route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'not_found', message: 'no' } }) }));
  // The routes come first: the dashboard reads the config right after signing in.
  await login(page, 'admin');
  await page.goto('/#/settings/dvb');

  const global = page.getByRole('region', { name: 'Global descrambling' });
  await expect(global).toBeVisible();
  // One softcam: it is the primary, and there is no backup yet.
  await expect(global.getByRole('combobox', { name: 'Primary softcam' })).toHaveValue('cam1');
  await expect(global.getByText('No backup')).toBeVisible();

  // Two backups, searched by name; the second moves above the first.
  const add = global.getByRole('combobox', { name: 'Add a backup softcam' });
  await pick(page, add, /^cam2\b/);
  await pick(page, add, /^cam3\b/);
  const rows = global.getByRole('list', { name: 'Backup softcams' }).getByRole('listitem');
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0)).toContainText('cam2');
  await expect(rows.nth(1)).toContainText('cam3');
  await global.getByRole('button', { name: 'Move backup cam3 up' }).click();
  await expect(rows.nth(0)).toContainText('cam3');
  await expect(rows.nth(1)).toContainText('cam2');
  await expect(global.getByRole('button', { name: 'Move backup cam3 up' })).toBeDisabled();

  // Picking a backup as the primary swaps them: the old primary takes its place.
  await pick(page, global.getByRole('combobox', { name: 'Primary softcam' }), /^cam3\b/);
  await expect(global.getByRole('combobox', { name: 'Primary softcam' })).toHaveValue('cam3');
  await expect(rows.nth(0)).toContainText('cam1');
  await expect(rows.nth(1)).toContainText('cam2');

  // Mode and the tunables (failures before failover, return-after).
  await global.getByRole('group', { name: /^Mode/ }).getByRole('button', { name: 'In parallel' }).click();
  await global.getByText('More options').first().click();
  await global.getByLabel(/^Switch to the next softcam after/).fill('2');
  await global.getByLabel(/^Return after/).fill('45');

  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: /^Save/ }).click();
  await expect.poll(() => saved.length).toBeGreaterThan(0);
  expect(saved[0].descramble).toMatchObject({ type: 'cam', cams: ['cam3', 'cam1', 'cam2'], mode: 'parallel', failover_after: 2, return_after_s: 45 });
});
