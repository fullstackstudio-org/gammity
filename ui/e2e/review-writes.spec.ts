// Every config write goes through the review dialog with the revision it was opened at, and a 409
// never overwrites silently. These specs cover the paths that used to write without a review or
// with a fresh revision: a settings conflict, the new stream wizard, the Cluster page, the user
// switch and the single delete of a stream.
import { expect, test } from '@playwright/test';
import { configInFile, confirmSave, login, signedIn, streamsInFile } from './helpers';

const PASSWORD = 'e2e-password-1';
const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);
const envelope = (data: unknown, revision = 'r2') => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision }) });
const failure = (status: number, code: string, message: string, revision = 'r9') => ({
  status,
  contentType: 'application/json',
  body: JSON.stringify({ ok: false, error: { code, message }, revision }),
});

test('settings: after a conflict the re-apply reviews against the latest config and rolls nothing back', async ({ browser, playwright }) => {
  const second = await signedIn(browser, 'admin');
  await second.goto('/#/settings/system');
  await expect(second.getByLabel(/^Lines kept in the dashboard/)).toBeVisible();
  const before = streamsInFile().find((s) => s.id === 'demo');

  // Another writer changes something outside this section (a stream), after the form was loaded.
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const reply = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await reply.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const current = await api.get('/api/v1/streams/demo');
  const revision = ((await current.json()) as { revision: string }).revision;
  const patched = await api.patch('/api/v1/streams/demo', { data: { description: 'Written by another writer' }, headers: { 'X-CSRF-Token': csrf, 'If-Match': revision } });
  expect(patched.ok(), await patched.text()).toBe(true);

  await second.getByLabel(/^Lines kept in the dashboard/).fill('888');
  await second.getByRole('button', { name: 'Save', exact: true }).click();
  await confirmSave(second);
  await expect(second.getByText('The configuration changed since you opened this form')).toBeVisible();
  // There is no way to save the stale form as it is.
  await expect(second.getByRole('button', { name: 'Overwrite anyway' })).toHaveCount(0);
  expect(configInFile().logging?.ring_size).not.toBe(888);

  await second.getByRole('button', { name: 'Reload and re-apply' }).click();
  const review = second.getByRole('dialog');
  const diff = review.getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('888');
  // The diff is against the latest config: the other writer's stream is not part of it.
  await expect(diff).not.toContainText('Written by another writer');
  await confirmSave(second);
  await expect(second.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().logging.ring_size).toBe(888);
  // Nothing was rolled back.
  expect(streamsInFile().find((s) => s.id === 'demo')?.description).toBe('Written by another writer');

  // Put the stream back as it was.
  const latest = await api.get('/api/v1/streams/demo');
  const patched2 = await api.patch('/api/v1/streams/demo', {
    data: { description: before?.description ?? null },
    headers: { 'X-CSRF-Token': csrf, 'If-Match': ((await latest.json()) as { revision: string }).revision },
  });
  expect(patched2.ok(), await patched2.text()).toBe(true);
  await api.dispose();
  await second.context().close();
});

test('the new stream wizard says when the configuration changed and offers to try again', async ({ page }) => {
  await login(page, 'admin');
  let attempts = 0;
  await page.route('**/api/v1/streams', (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    attempts += 1;
    return route.fulfill(failure(409, 'revision_conflict', 'the configuration changed'));
  });
  await page.goto('/#/streams/+new');
  const wizard = page.getByRole('region', { name: 'New stream', exact: true });
  const step = page.locator('.step:not([hidden])');
  await step.getByRole('radio', { name: /^UDP/ }).click();
  await step.getByLabel('Address').fill('127.0.0.1');
  await step.getByLabel('Port').fill('15999');
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await step.getByLabel('Name', { exact: true }).fill('Conflict channel');
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByRole('button', { name: 'Create stream' }).click();
  const review = page.getByRole('dialog', { name: 'Create stream' });
  await review.getByRole('button', { name: /^Create stream/ }).click();
  await expect.poll(() => attempts).toBe(1);

  // The review closes and the wizard shows why nothing was created.
  await expect(page.getByRole('alert').filter({ hasText: 'The configuration changed while you were creating this stream.' })).toBeVisible();
  expect(streamsInFile().some((s) => s.name === 'Conflict channel')).toBe(false);
  await page.getByRole('button', { name: 'Reload and try again' }).click();
  await expect(page.getByRole('dialog', { name: 'Create stream' })).toBeVisible();
  await expect(page.getByRole('alert').filter({ hasText: 'The configuration changed while you were creating this stream.' })).toHaveCount(0);
  expect(streamsInFile().some((s) => s.name === 'Conflict channel')).toBe(false);
});

test('cluster: saving the shared sections goes through the review, with the revision the edits started from', async ({ page }) => {
  const cluster = { id: 'n1', groups: [{ id: 'g1', nodes: ['n1'] }] };
  let revision = 'rev-a';
  const puts: { ifMatch: string | undefined; body: { cluster?: { sync?: { share?: string[] } } } }[] = [];
  const plans: unknown[] = [];
  await page.route('**/api/v1/cluster/shared', (route) =>
    route.fulfill(
      envelope({
        status: { enabled: true, applied: { term: 1, seq: 1 } },
        controller: 'n1',
        is_controller: true,
        nodes: [{ id: 'n1', parts: [] }],
      }),
    ),
  );
  await page.route('**/api/v1/config', async (route) => {
    const method = route.request().method();
    if (method === 'PUT') {
      puts.push({ ifMatch: route.request().headers()['if-match'], body: route.request().postDataJSON() });
      revision = 'rev-b';
      return route.fulfill(envelope({ revision }));
    }
    if (method !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    json.data.config.cluster = cluster;
    json.data.status.revision = revision;
    json.revision = revision;
    return route.fulfill({ response, json });
  });
  await page.route('**/api/v1/config/plan', (route) => {
    plans.push(route.request().postDataJSON());
    return route.fulfill(
      envelope({
        base_revision: revision,
        severity: 'none',
        summary: 'The controller distributes this to every node.',
        items: [],
        validation: { valid: true, problems: [] },
        cluster: { controller: 'n1', not_controller: false, scope: 'cluster', shared: true },
      }),
    );
  });
  await login(page, 'admin');
  await page.goto('/#/nodes/shared');
  const scope = page.getByRole('region', { name: /Whole cluster/ }).or(page.locator('section.panel', { hasText: 'Whole cluster' }));
  await scope.getByRole('button', { name: /^Single sections/ }).click();
  await scope.getByRole('checkbox').nth(0).check();

  // While edits are open the config the edits started from stays: a newer revision does not replace it.
  revision = 'rev-newer';
  await page.waitForTimeout(6_000);
  expect(puts).toHaveLength(0);

  await page.getByRole('button', { name: 'Review and save' }).click();
  const review = page.getByRole('dialog', { name: 'Review the shared configuration' });
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"share"');
  await expect(review).toContainText('The controller distributes this to every node.');
  expect(puts, 'nothing is written before the confirm').toHaveLength(0);
  expect(plans.length).toBeGreaterThan(0);
  await review.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText('Shared configuration saved.')).toBeVisible();
  expect(puts).toHaveLength(1);
  expect(puts[0].ifMatch).toBe('rev-a');
  expect(puts[0].body.cluster?.sync?.share?.length).toBe(1);
});

test('cluster: a node that is not the controller says where shared config is changed', async ({ page }) => {
  await page.route('**/api/v1/cluster/shared', (route) =>
    route.fulfill(envelope({ status: { enabled: true }, controller: 'n0', is_controller: false, nodes: [{ id: 'n1', parts: [] }] })),
  );
  await page.route('**/api/v1/config', async (route) => {
    const method = route.request().method();
    if (method === 'PUT') {
      return route.fulfill({
        status: 409,
        contentType: 'application/json',
        body: JSON.stringify({ ok: false, error: { code: 'not_controller', message: 'not the controller' }, controller: { id: 'n0', api_url: 'http://n0.invalid:8000' } }),
      });
    }
    if (method !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    json.data.config.cluster = { id: 'n1' };
    return route.fulfill({ response, json });
  });
  await page.route('**/api/v1/config/plan', (route) =>
    route.fulfill(envelope({ base_revision: 'x', severity: 'none', summary: 'Refused here.', items: [], validation: { valid: true, problems: [] } })),
  );
  await login(page, 'admin');
  await page.goto('/#/nodes/shared');
  const whole = page.locator('section.panel', { hasText: 'Whole cluster' });
  await whole.getByRole('button', { name: /^Single sections/ }).click();
  await whole.getByRole('checkbox').nth(0).check();
  await page.getByRole('button', { name: 'Review and save' }).click();
  await confirmSave(page);
  const note = page.getByRole('alert').filter({ hasText: 'Only the controller changes shared config.' });
  await expect(note).toBeVisible();
  await expect(note.getByRole('link', { name: "Open the controller's dashboard" })).toHaveAttribute('href', 'http://n0.invalid:8000');
});

test('users: turning a user on or off is reviewed first and sent with the revision of the review', async ({ page }) => {
  const users = [
    { name: 'ann', role: 'admin', enabled: true, allow: [], must_change_password: false, two_factor: false },
    { name: 'bob', role: 'observer', enabled: true, allow: [], must_change_password: false, two_factor: false },
  ];
  const puts: { url: string; ifMatch: string | undefined; body: unknown }[] = [];
  await page.route('**/api/v1/users', (route) => (route.request().method() === 'GET' ? route.fulfill(envelope(users, 'u1')) : route.continue()));
  await page.route('**/api/v1/users/bob', (route) => {
    puts.push({ url: route.request().url(), ifMatch: route.request().headers()['if-match'], body: route.request().postDataJSON() });
    users[1].enabled = false;
    return route.fulfill(envelope({ name: 'bob', revision: 'u2' }, 'u2'));
  });
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  const row = page.getByRole('row').filter({ hasText: 'bob' });
  await row.getByRole('switch').click();
  const review = page.getByRole('dialog', { name: 'Turn off bob' });
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"enabled"');
  expect(puts, 'one click on the switch writes nothing').toHaveLength(0);
  // Backing out leaves it on.
  await review.getByRole('button', { name: 'Back to editing' }).click();
  expect(puts).toHaveLength(0);
  await expect(row.getByRole('switch')).toHaveAttribute('aria-checked', 'true');

  await row.getByRole('switch').click();
  await confirmSave(page);
  await expect.poll(() => puts.length).toBe(1);
  expect(puts[0].ifMatch).toBe('u1');
  expect(puts[0].body).toEqual({ enabled: false });
});

test('a single stream is deleted through the review, with the revision it was read at', async ({ page, playwright }) => {
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${port}` });
  const login1 = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await login1.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const rev = async () => ((await (await api.get('/api/v1/config')).json()) as { revision: string }).revision;
  const created = await api.post('/api/v1/streams', {
    data: {
      id: 'review-del',
      name: 'Review delete',
      inputs: [{ type: 'udp', id: 'main', address: '127.0.0.1', port: 15998 }],
      outputs: [{ type: 'http_ts', id: 'ts' }],
    },
    headers: { 'X-CSRF-Token': csrf, 'If-Match': await rev() },
  });
  expect(created.ok(), await created.text()).toBe(true);
  await api.dispose();

  await login(page, 'admin');
  await page.goto('/#/streams/review-del');
  await expect(page.getByRole('heading', { name: 'Review delete' })).toBeVisible();
  await page.getByRole('region', { name: 'Unsaved changes' }).getByRole('button', { name: 'Delete stream' }).click();
  const review = page.getByRole('dialog', { name: 'Delete stream review-del' });
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"id": "review-del"');
  // Nothing is removed before the confirm.
  expect(streamsInFile().some((s) => s.id === 'review-del')).toBe(true);
  await review.getByRole('button', { name: /^Delete stream/ }).click();
  await expect(page.getByText('Stream Review delete deleted.')).toBeVisible();
  await expect(page).toHaveURL(/#\/streams$/);
  expect(streamsInFile().some((s) => s.id === 'review-del')).toBe(false);
});
