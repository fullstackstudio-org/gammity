// Multiplexes, and the adapter form that picks one. Runs before the stream page specs read the multiplex.
import { expect, test } from '@playwright/test';
import { pick } from './pick';
import { login, multiplexesInFile, reviewAndSave, sectionTab, unsavedBar } from './helpers';

test('create a multiplex from two streams, see it run and remove a service', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/multiplexes');
  await expect(page.getByText('No multiplexes.', { exact: true })).toBeVisible();
  await page.getByRole('link', { name: 'New multiplex' }).first().click();
  await page.getByLabel(/^ID/).first().fill('e2e-mux');
  await page.getByLabel('Name', { exact: true }).fill('E2E multiplex');
  await page.getByLabel('Transport stream ID').fill('1001');
  await page.getByLabel('Original network ID').fill('8720');

  // The NIT needs a network.
  await sectionTab(page, 'Delivery & SI').click();
  await page.getByLabel('Network ID', { exact: true }).fill('8720');
  await page.getByLabel('Network name').fill('E2E net');

  await sectionTab(page, 'Services').click();
  await page.getByRole('button', { name: 'Add service' }).click();
  await page.getByRole('button', { name: 'Add service' }).click();
  await pick(page, page.locator('#svc-0-stream'), /^demo\b/);
  await pick(page, page.locator('#svc-1-stream'), /^second\b/);
  // Two services cannot share a channel number: the form says so before anything is sent.
  await page.getByLabel('Channel number (LCN)').nth(1).fill('1');
  await expect(page.getByText('Channel number 1 is already used by service 1.')).toBeVisible();
  await page.getByLabel('Channel number (LCN)').nth(1).fill('2');
  await expect(page.getByText('is already used')).toHaveCount(0);

  // Creating goes through the review dialog too: the new multiplex as it will be written, then the confirm.
  await page.getByRole('button', { name: 'Create multiplex' }).click();
  const review = page.getByRole('dialog', { name: 'Create multiplex' });
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"id": "e2e-mux"');
  expect(multiplexesInFile().find((m) => m.id === 'e2e-mux'), 'nothing is written before the confirm').toBeUndefined();
  await review.getByRole('button', { name: /^Create multiplex/ }).click();
  await expect(page.getByText('Multiplex e2e-mux created.')).toBeVisible();
  await expect(page).toHaveURL(/#\/multiplexes\/e2e-mux$/);
  const created = multiplexesInFile().find((m) => m.id === 'e2e-mux');
  expect(created, 'the multiplex is in the config file').toBeTruthy();
  expect(created?.services.map((s) => s.stream)).toEqual(['demo', 'second']);
  expect(created?.services.map((s) => s.lcn)).toEqual([1, 2]);

  // It runs: both services come on air.
  await expect(page.getByRole('heading', { name: 'E2E multiplex' })).toBeVisible();
  await page.goto('/#/multiplexes/e2e-mux/services');
  await expect(page.locator('[data-service] .state', { hasText: 'On air' })).toHaveCount(2, { timeout: 30_000 });
  await page.goto('/#/multiplexes');
  await expect(page.getByRole('row').filter({ hasText: 'E2E multiplex' })).toContainText('2 of 2 on air');

  // Remove the second service: the multiplex keeps running with one.
  await page.goto('/#/multiplexes/e2e-mux/services');
  await page.getByRole('button', { name: 'Remove service 2' }).click();
  await reviewAndSave(page);
  await expect(page.getByText('Multiplex e2e-mux saved.')).toBeVisible();
  await expect(page.locator('[data-service] .state', { hasText: 'On air' })).toHaveCount(1, { timeout: 30_000 });
  expect(multiplexesInFile().find((m) => m.id === 'e2e-mux')?.services).toHaveLength(1);

  // The stream shows where it is used.
  await page.goto('/#/streams/demo');
  await expect(page.getByText('Used in multiplex')).toBeVisible();
});

test('an external CI adapter has its own fields and sends no tuning', async ({ page }) => {
  await login(page, 'admin');
  let sent: Record<string, unknown> | null = null;
  await page.route('**/api/v1/adapters', async (route) => {
    if (route.request().method() === 'POST') {
      sent = route.request().postDataJSON();
      await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data: { id: 'ci-test', revision: 'x' }, revision: 'x' }) });
    } else await route.continue();
  });
  await page.goto('/#/adapters/+new');
  await page.getByRole('group', { name: 'Kind of adapter' }).getByRole('button', { name: 'External CI card' }).click();
  await expect(sectionTab(page, 'Tuning')).toHaveCount(0);
  await page.getByLabel(/^ID/).first().fill('ci-test');
  await pick(page, page.getByLabel(/^Multiplex to descramble/), /^e2e-mux\b/);
  await page.getByLabel(/^Device/).first().fill('1');
  await page.getByLabel(/^CA delay/).fill('3');
  await page.getByRole('button', { name: 'Create adapter' }).click();
  // The review comes first; nothing is sent until it is confirmed.
  const review = page.getByRole('dialog', { name: 'Create adapter' });
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"id": "ci-test"');
  expect(sent).toBeNull();
  await review.getByRole('button', { name: /^Create adapter/ }).click();
  await expect.poll(() => sent).not.toBeNull();
  const body = sent as unknown as Record<string, any>;
  expect(body.type).toBe('ci');
  expect(body.multiplex).toBe('e2e-mux');
  expect(body.ci.device).toBe(1);
  expect(body.ci.ca_delay_s).toBe(3);
  expect(body.tune).toBeUndefined();
});

test('edit a multiplex in place: a service next to its live state, two tabs saved in one change', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/multiplexes/e2e-mux/services');
  const card = page.locator('[data-service]').first();
  await expect(card.locator('.state')).toHaveText('On air', { timeout: 30_000 });
  await card.getByLabel('Service name').fill('Renamed service');
  await sectionTab(page, 'Overview').click();
  await page.getByLabel('Name', { exact: true }).fill('E2E multiplex edited');
  await expect(unsavedBar(page)).toContainText('2 unsaved changes');
  await reviewAndSave(page);
  await expect(page.getByText('Multiplex e2e-mux saved.')).toBeVisible();
  const saved = multiplexesInFile().find((m) => m.id === 'e2e-mux') as unknown as { name: string; services: { name?: string }[] };
  expect(saved.name).toBe('E2E multiplex edited');
  expect(saved.services[0].name).toBe('Renamed service');

  // The live state is still there, and so is the page.
  await sectionTab(page, 'Services').click();
  await expect(page.locator('[data-service]').first().locator('.state')).toHaveText('On air', { timeout: 30_000 });
});

test('a multiplex can be deleted from its row in the list (through the review)', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/multiplexes');
  await page.getByRole('button', { name: 'Delete E2E multiplex edited' }).click();
  const review = page.getByRole('dialog', { name: 'Delete multiplex e2e-mux' });
  await expect(review).toContainText('are removed from the config');
  // Later tests use the multiplex: closing the review keeps it.
  await page.keyboard.press('Escape');
  await expect(review).toHaveCount(0);
  expect(multiplexesInFile().some((m) => m.id === 'e2e-mux')).toBe(true);
});

test('an observer sees the multiplex services as plain values', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/multiplexes/e2e-mux/services');
  await expect(page.locator('[data-service]').first().locator('input, select')).toHaveCount(0);
});
