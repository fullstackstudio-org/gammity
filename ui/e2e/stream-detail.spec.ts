// The stream page: its tabs, creating and renaming a stream, editing in place and the unsaved-changes bar.
// The tests run in this order on one server: the later ones use the streams the earlier ones made.
import { expect, test } from '@playwright/test';
import { pick } from './pick';
import { confirmSave, login, reviewAndSave, reviewButton, sectionTab, signedIn, streamsInFile, unsavedBar } from './helpers';

test('login, stream table and stream detail', async ({ page }) => {
  await login(page, 'admin');
  await page.getByRole('link', { name: 'Streams', exact: true }).first().click();
  const row = page.getByRole('row').filter({ hasText: 'Demo channel' });
  await expect(row).toBeVisible();
  await row.click();
  await expect(page.getByRole('heading', { name: 'Demo channel' })).toBeVisible();
  await expect(page.getByRole('navigation', { name: 'Stream sections' })).toBeVisible();
  // The settings are on the page itself: no separate editor to open first.
  await expect(page.getByLabel('Name', { exact: true })).toHaveValue('Demo channel');
  await expect(page.getByRole('link', { name: 'Duplicate' })).toBeVisible();
});

test('stream page: playback addresses, sticky footer with Delete and a Save that waits for a change', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/outputs');
  const urls = page.getByRole('region', { name: 'Playback addresses' });
  await expect(urls).toContainText('HTTP-TS');
  await expect(urls).toContainText('/play/demo');
  await expect(urls.getByRole('button', { name: /^Copy the HTTP-TS address/ })).toBeVisible();

  const footer = page.getByRole('region', { name: 'Unsaved changes' });
  await expect(footer.getByRole('button', { name: 'Delete stream' })).toBeVisible();
  await expect(footer.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  await sectionTab(page, 'Overview').click();
  await page.getByLabel('Description', { exact: true }).fill('Typed in the e2e test');
  await expect(footer.getByRole('button', { name: 'Save', exact: true })).toBeEnabled();
  await footer.getByRole('button', { name: 'Discard' }).click();
  await footer.getByRole('button', { name: 'Yes' }).click();
  await expect(footer.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();

  // The sessions of the stream are on the Play sessions tab.
  await sectionTab(page, 'Play sessions').click();
  const head = page.getByRole('row').first();
  for (const name of ['Protocol', 'Address', 'Transmitted', 'Duration', 'Token', 'User', 'User agent']) {
    await expect(head.getByRole('columnheader', { name, exact: true })).toBeVisible();
  }
});

test('create a stream with a UDP input and an HLS output through the form', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByRole('link', { name: 'Add stream' }).click();
  await page.getByLabel(/^ID/).first().fill('e2e-new');
  await page.getByLabel('Name', { exact: true }).fill('E2E stream');
  // Create mode shows the settings tabs only: there is no live state yet.
  await expect(sectionTab(page, 'Analysis')).toHaveCount(0);
  await expect(sectionTab(page, 'Play sessions')).toHaveCount(0);

  await sectionTab(page, 'Input').click();
  await page.getByLabel(/^Address/).fill('127.0.0.1');
  await page.getByLabel(/^Port/).fill('15000');

  await sectionTab(page, 'Output').click();
  await pick(page, page.getByLabel('Type of the new output'), /^hls\b/);
  await page.getByRole('button', { name: 'Add output' }).click();
  await expect(page.getByRole('region', { name: 'output 1' })).toBeVisible();

  await page.getByRole('button', { name: 'Create stream' }).click();
  await expect(page.getByText('Stream e2e-new created.')).toBeVisible();
  await expect(page).toHaveURL(/#\/streams\/e2e-new$/);

  const created = streamsInFile().find((s) => s.id === 'e2e-new');
  expect(created, 'the stream is in the config file').toBeTruthy();
  expect(created?.name).toBe('E2E stream');
  expect(created?.inputs[0]).toMatchObject({ type: 'udp', address: '127.0.0.1', port: 15000 });
  expect(created?.outputs?.some((o) => o.type === 'hls')).toBe(true);
});

test('secrets stay hidden and are kept when the form is saved without touching them', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await page.getByLabel(/^ID/).first().fill('e2e-secret');
  await sectionTab(page, 'Input').click();
  await pick(page, page.getByLabel('Type of input 1'), /^srt\b/);
  const input = page.getByRole('region', { name: 'input 1' });
  await input.getByLabel(/^Mode/).selectOption('caller');
  await input.getByLabel('Host', { exact: true }).fill('127.0.0.1');
  await input.getByLabel(/^Port/).fill('19000');
  await input.getByLabel('Passphrase').fill('secret-passphrase-123');
  await page.getByRole('button', { name: 'Create stream' }).click();
  await expect(page.getByText('Stream e2e-secret created.')).toBeVisible();

  await page.goto('/#/streams/e2e-secret/inputs');
  await expect(page.getByText('Stored. Kept unless you change it.')).toBeVisible();
  await expect(page.locator('input[type="password"]')).toHaveCount(0);
  await sectionTab(page, 'Overview').click();
  await page.getByLabel('Name', { exact: true }).fill('Secret keeper');
  await reviewAndSave(page);
  await expect(page.getByText('Stream e2e-secret saved.')).toBeVisible();
  const saved = streamsInFile().find((s) => s.id === 'e2e-secret') as unknown as { inputs: { passphrase?: string }[] };
  expect(saved.inputs[0].passphrase).toBe('secret-passphrase-123');
});

test('server problems show at the field', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await page.getByLabel(/^ID/).first().fill('demo');
  await sectionTab(page, 'Input').click();
  await page.getByLabel(/^Address/).fill('127.0.0.1');
  await page.getByRole('button', { name: 'Create stream' }).click();
  await sectionTab(page, 'Overview').click();
  await expect(page.getByText('A stream with this id already exists.').first()).toBeVisible();
});

test('two browsers editing one stream: the second gets the conflict message and can re-apply', async ({ browser }) => {
  const first = await signedIn(browser, 'admin');
  const second = await signedIn(browser, 'admin');
  await first.goto('/#/streams/demo');
  await second.goto('/#/streams/demo');
  await expect(first.getByLabel('Name', { exact: true })).toHaveValue('Demo channel');
  await expect(second.getByLabel('Name', { exact: true })).toHaveValue('Demo channel');

  await first.getByLabel('Name', { exact: true }).fill('Renamed by the first');
  await reviewAndSave(first);
  await expect(first.getByText('Stream demo saved.')).toBeVisible();

  // The second browser is told that the config changed, without blocking the form.
  await expect(second.getByText('The configuration changed.')).toBeVisible();
  await second.bringToFront();
  await second.getByLabel('Description', { exact: true }).fill('Written by the second');
  await reviewAndSave(second);
  await expect(second.getByText('The configuration changed since you opened this page')).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'demo')?.description).toBeUndefined();

  await second.getByRole('button', { name: 'Reload and re-apply' }).click();
  await expect(second.getByLabel('Name', { exact: true })).toHaveValue('Renamed by the first');
  await expect(second.getByLabel('Description', { exact: true })).toHaveValue('Written by the second');
  await reviewAndSave(second);
  await expect(second.getByText('Stream demo saved.')).toBeVisible();

  const demo = streamsInFile().find((s) => s.id === 'demo');
  expect(demo?.name).toBe('Renamed by the first');
  expect(demo?.description).toBe('Written by the second');
  await first.context().close();
  await second.context().close();
});

test('the id of a stream can be changed: validated, reviewed with its impact, then sent as a rename', async ({ page }) => {
  const envelope = (data: unknown) => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'x' }) });
  await login(page, 'admin');
  await page.goto('/#/streams/second');
  const idField = page.getByLabel(/^ID/).first();
  await expect(idField).toBeEnabled();

  // The same rules as on create, and an id that is taken is refused before anything is sent.
  await idField.fill('Bad Id');
  await reviewButton(page).click();
  await expect(page.getByText(/Not valid/).first()).toBeVisible();
  await idField.fill('demo');
  await reviewButton(page).click();
  await expect(page.getByText('A stream or multiplex with this id already exists. Pick another id.').first()).toBeVisible();
  await expect(page.getByRole('dialog')).toBeHidden();

  await page.route(/\/api\/v1\/streams\/second\/plan\?action=rename$/, (route) =>
    route.fulfill(
      envelope({
        base_revision: 'x',
        severity: 'wide',
        summary: 'Renaming second restarts it and updates 1 multiplex.',
        validation: { valid: true, problems: [], warnings: [] },
        items: [
          { kind: 'stream', id: 'second', action: 'rename', severity: 'local', description: 'Viewers on /play/second are disconnected', interrupts: true, affected_streams: [], affected_multiplexes: ['e2e-mux'], fields: ['id'] },
          { kind: 'multiplex', id: 'e2e-mux', action: 'update_meta', severity: 'meta', description: 'Service reference is updated', interrupts: false, affected_streams: [], affected_multiplexes: [], fields: ['services[0].stream'] },
        ],
      }),
    ),
  );
  let sent: Record<string, unknown> | null = null;
  await page.route('**/api/v1/streams/second/rename', async (route) => {
    sent = route.request().postDataJSON();
    await route.fulfill(envelope({ id: 'second-renamed', revision: 'y' }));
  });
  await idField.fill('second-renamed');
  await reviewButton(page).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText(/second becomes second-renamed/)).toBeVisible();
  await expect(dialog.getByText('Service reference is updated')).toBeVisible();
  await dialog.getByRole('button', { name: /^Save and restart/ }).click();
  await expect.poll(() => (sent as { id?: string } | null)?.id).toBe('second-renamed');
  // The edited settings travel in the same request, so the rename is one config change.
  expect((sent as unknown as { stream: { id: string } }).stream.id).toBe('second-renamed');
  await expect(page).toHaveURL(/#\/streams\/second-renamed$/);
});

test('edit an output on the Outputs tab: review the impact, save, and the live state stays on screen', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/outputs');
  const card = page.getByRole('region', { name: 'output 1' });
  // The live state of the output sits on top of its own settings.
  await expect(card.locator('[data-output="ts"]')).toBeVisible();
  await expect(unsavedBar(page)).not.toContainText('unsaved change');

  await card.getByLabel(/^Max clients/).fill('7');
  await expect(unsavedBar(page)).toContainText('1 unsaved change');
  await reviewButton(page).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('max_clients');
  await confirmSave(page);
  await expect(page.getByText('Stream demo saved.')).toBeVisible();
  await expect.poll(() => (streamsInFile().find((s) => s.id === 'demo')?.outputs ?? [])[0]).toMatchObject({ max_clients: 7 });

  // Saving keeps the page and the live state; the bar goes away.
  await expect(card.locator('[data-output="ts"]')).toBeVisible();
  await expect(card.getByLabel(/^Max clients/)).toHaveValue('7');
  await expect(unsavedBar(page)).not.toContainText('unsaved change');
});

test('changes on two tabs are saved together in one request', async ({ page }) => {
  await login(page, 'admin');
  let puts = 0;
  page.on('request', (r) => {
    if (r.method() === 'PUT' && /\/api\/v1\/streams\/demo$/.test(r.url())) puts += 1;
  });
  await page.goto('/#/streams/demo');
  await page.getByLabel('Name', { exact: true }).fill('Two tabs');
  await sectionTab(page, 'Output').click();
  await page.getByRole('region', { name: 'output 1' }).getByLabel(/^Max clients/).fill('9');

  await expect(unsavedBar(page)).toContainText('2 unsaved changes');
  // The tabs that hold changes carry a dot.
  await expect(sectionTab(page, 'Overview').getByRole('img', { name: 'unsaved changes' })).toBeVisible();
  await expect(sectionTab(page, 'Output').getByRole('img', { name: 'unsaved changes' })).toBeVisible();
  await expect(sectionTab(page, 'Input').getByRole('img', { name: 'unsaved changes' })).toHaveCount(0);

  await reviewAndSave(page);
  await expect(page.getByText('Stream demo saved.')).toBeVisible();
  expect(puts).toBe(1);
  const demo = streamsInFile().find((s) => s.id === 'demo') as unknown as { name: string; outputs: { max_clients: number }[] };
  expect(demo.name).toBe('Two tabs');
  expect(demo.outputs[0].max_clients).toBe(9);
});

test('discard throws the unsaved changes of every tab away', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  const name = page.getByLabel('Name', { exact: true });
  const before = await name.inputValue();
  await name.fill('Throwaway');
  await expect(unsavedBar(page)).toBeVisible();
  await unsavedBar(page).getByRole('button', { name: 'Discard' }).click();
  await unsavedBar(page).getByRole('button', { name: 'Yes' }).click();
  await expect(name).toHaveValue(before);
  await expect(unsavedBar(page)).not.toContainText('unsaved change');
});

test('leaving a page with unsaved changes asks first; moving between its tabs does not', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  await page.getByLabel('Name', { exact: true }).fill('Unsaved name');
  let asked = '';
  page.once('dialog', (d) => {
    asked = d.message();
    void d.dismiss();
  });
  await page.getByRole('link', { name: 'Streams', exact: true }).first().click();
  await expect.poll(() => asked).toContain('Discard your unsaved changes');
  await expect(page).toHaveURL(/#\/streams\/demo$/);
  await expect(page.getByLabel('Name', { exact: true })).toHaveValue('Unsaved name');

  // Another tab of the same page is not leaving.
  asked = '';
  page.on('dialog', (d) => {
    asked = `unexpected: ${d.message()}`;
    void d.dismiss();
  });
  await sectionTab(page, 'Input').click();
  await expect(page).toHaveURL(/#\/streams\/demo\/inputs$/);
  await sectionTab(page, 'Overview').click();
  await expect(page.getByLabel('Name', { exact: true })).toHaveValue('Unsaved name');
  expect(asked).toBe('');
  page.removeAllListeners('dialog');

  // Accepting leaves the page.
  page.once('dialog', (d) => void d.accept());
  await page.getByRole('link', { name: 'Streams', exact: true }).first().click();
  await expect(page).toHaveURL(/#\/streams$/);
});

test('an observer sees the settings as plain values, without form controls or a save bar', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/streams/demo/outputs');
  const card = page.getByRole('region', { name: 'output 1' });
  await expect(card.locator('[data-output="ts"]')).toBeVisible();
  await expect(card).toContainText('Max clients');
  await expect(card.locator('input, select, textarea')).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Add output' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await expect(unsavedBar(page)).toHaveCount(0);
  await expect(page.getByText(/can look at the configuration but not change it/)).toBeVisible();

  await page.goto('/#/streams/demo');
  await expect(page.getByLabel('Name', { exact: true })).toHaveCount(0);
  await expect(page.locator('main').getByText('Two tabs').first()).toBeVisible();
});

test('rename a stream from the Overview tab', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/e2e-new');
  await expect(page.getByLabel(/^ID/).first()).toBeEnabled();
  await page.getByLabel(/^ID/).first().fill('e2e-new-renamed');
  await expect(page.getByText(/Saving renames this stream/)).toBeVisible();
  await reviewButton(page).click();
  await expect(page.getByRole('dialog').getByText(/e2e-new becomes e2e-new-renamed/)).toBeVisible();
  await confirmSave(page);
  await expect(page).toHaveURL(/#\/streams\/e2e-new-renamed$/);
  await expect.poll(() => streamsInFile().map((s) => s.id)).toContain('e2e-new-renamed');
  expect(streamsInFile().map((s) => s.id)).not.toContain('e2e-new');
});
