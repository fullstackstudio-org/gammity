// Settings, System, Updates: the dashboard updater in each of its states. GET and POST
// /system/update are mocked (a real update would replace the binary of the test server); the
// config write behind the switch is real and goes through the review dialog.
import { expect, test, type Page, type Route } from '@playwright/test';
import { configInFile, confirmSave, login } from './helpers';

interface Run {
  format: number;
  state: string;
  from?: string;
  to?: string;
  error?: string;
  updated_at_ms: number;
  finished_at_ms?: number;
  log?: string[];
}

interface Mock {
  enabled: boolean;
  helper: boolean;
  run?: Run;
  /** The states `GET` walks through after a POST, one per call. */
  script: string[];
  posted: unknown[];
  /** Calls to GET answered with a dropped connection (the restart). */
  dropAt: number;
}

const json = (data: unknown, status = 200) => ({ status, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'r' }) });

function run(state: string, extra: Partial<Run> = {}): Run {
  return { format: 1, state, from: '0.4.0', to: 'v0.5.0', updated_at_ms: Date.now(), ...extra };
}

async function mockUpdate(page: Page, mock: Mock) {
  let calls = 0;
  await page.route('**/api/v1/system/update', async (route: Route) => {
    const request = route.request();
    if (request.method() === 'POST') {
      mock.posted.push(request.postDataJSON());
      mock.run = run('requested');
      await route.fulfill(json({ id: 'abc', from: '0.4.0', to: 'v0.5.0', state: 'requested' }, 202));
      return;
    }
    if (mock.script.length > 0 && mock.run) {
      calls++;
      if (calls === mock.dropAt) {
        await route.abort('connectionrefused');
        return;
      }
      const next = mock.script.shift()!;
      mock.run = run(next, next === 'done' || next === 'rolled_back' ? { finished_at_ms: Date.now() } : {});
    }
    await route.fulfill(
      json({
        enabled: true,
        command: 'sudo gammity update',
        current: '0.4.0',
        latest: 'v0.5.0',
        update_available: true,
        url: 'https://example.test/releases/v0.5.0',
        checked_at_ms: Date.now(),
        api: { enabled: mock.enabled, helper: mock.helper, run: mock.run ?? null },
      }),
    );
  });
}

const fresh = (extra: Partial<Mock> = {}): Mock => ({ enabled: true, helper: true, script: [], posted: [], dropAt: -1, ...extra });

async function openUpdates(page: Page) {
  await login(page, 'admin');
  await page.goto('/#/settings/system');
  await expect(page.getByRole('heading', { name: 'Updates', exact: true })).toBeVisible();
}

test('updates: without the helper the block shows the command to run as root', async ({ page }) => {
  await mockUpdate(page, fresh({ helper: false }));
  await openUpdates(page);
  const block = page.getByRole('region', { name: 'Updates' });
  await expect(block).toContainText('Updating from the dashboard needs the update helper');
  await expect(block.getByRole('textbox', { name: 'install command' })).toHaveValue('sudo gammity service install');
  await expect(block.getByRole('button', { name: 'Copy install command' })).toBeVisible();
  await expect(block.getByRole('link', { name: 'Release notes' })).toHaveAttribute('href', 'https://example.test/releases/v0.5.0');
  await expect(block.getByRole('button', { name: /^Update to/ })).toHaveCount(0);
});

test('updates: the switch saves through the review dialog, both ways', async ({ page }) => {
  const mock = fresh();
  await mockUpdate(page, mock);
  await openUpdates(page);
  const block = page.getByRole('region', { name: 'Updates' });

  // On by default; turning it off writes an explicit false.
  await block.getByRole('switch', { name: 'Allow updates from the dashboard' }).click();
  const review = page.getByRole('dialog');
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"api": false');
  mock.enabled = false;
  await confirmSave(page);
  await expect.poll(() => configInFile().settings?.update?.api).toBe(false);

  // Now off: the block offers the switch as the one next step.
  await expect(block).toContainText('Updating from the dashboard is switched off');
  await expect(block.getByRole('button', { name: /^Update to/ })).toHaveCount(0);
  await block.getByRole('switch', { name: 'Allow updates from the dashboard' }).click();
  await expect(page.getByRole('dialog').getByRole('group', { name: 'Changes' })).toContainText('"api"');
  mock.enabled = true;
  await confirmSave(page);
  await expect.poll(() => configInFile().settings?.update?.api).toBeUndefined();
  await expect(block).toContainText('v0.5.0 is available');
});

test('updates: ready, progress through the steps and a restart, then done', async ({ page }) => {
  test.setTimeout(60_000);
  const mock = fresh({ script: ['downloading', 'installing', 'restarting', 'restarting', 'done'], dropAt: 4 });
  await mockUpdate(page, mock);
  await openUpdates(page);
  const block = page.getByRole('region', { name: 'Updates' });
  await expect(block).toContainText('v0.5.0 is available');

  await block.getByRole('button', { name: 'Update to v0.5.0' }).click();
  await block.getByRole('button', { name: 'Yes' }).click();
  expect(mock.posted).toEqual([{ version: 'v0.5.0' }]);

  const progress = block.getByLabel('Update progress');
  await expect(progress).toContainText('Updating from v0.4.0 to v0.5.0');
  await expect(progress.locator('li.now')).toHaveText(/Downloading|Installing|Restarting/);
  await expect(progress).toContainText('gammity is restarting', { timeout: 20_000 });
  await expect(block.getByRole('status')).toContainText('Last update', { timeout: 20_000 });
  await expect(block.getByRole('status')).toContainText('done');
});

test('updates: a rolled-back update says so and why', async ({ page }) => {
  const mock = fresh({ run: run('rolled_back', { finished_at_ms: Date.now(), error: 'the new version did not become healthy within 60 seconds' }) });
  await mockUpdate(page, mock);
  await openUpdates(page);
  const status = page.getByRole('region', { name: 'Updates' }).getByRole('status');
  await expect(status).toContainText('rolled back to the previous version');
  await expect(status).toContainText('did not become healthy within 60 seconds');
});
