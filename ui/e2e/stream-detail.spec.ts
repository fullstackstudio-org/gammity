// The stream page: its nine tabs, key settings and the More options of each tab, the drawers of
// inputs and outputs, old tab addresses, renaming and the unsaved-changes bar. Creating a stream is
// the wizard (new-stream.spec.ts); here one is made through it only to have something to edit.
// The tests run in this order on one server: the later ones use the streams the earlier ones made.
import { expect, test } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { placementOf, STREAM_PLACEMENT } from '../src/lib/streamedit';
import { INPUT_KEYS, OUTPUT_KEYS, splitKeys } from '../src/lib/streamkeys';
import {
  confirmSave,
  createStreamWithWizard,
  login,
  openAdvanced,
  reviewAndSave,
  reviewButton,
  SCHEMA,
  sectionTab,
  signedIn,
  streamsInFile,
  unsavedBar,
} from './helpers';

const drawer = (page: import('@playwright/test').Page) => page.getByRole('dialog').filter({ has: page.getByRole('button', { name: 'Done' }) });

test('login, stream table and stream page', async ({ page }) => {
  await login(page, 'admin');
  await page.getByRole('link', { name: 'Streams', exact: true }).first().click();
  const row = page.getByRole('row').filter({ hasText: 'Demo channel' });
  await expect(row).toBeVisible();
  await row.click();
  await expect(page.getByRole('heading', { name: 'Demo channel' })).toBeVisible();
  const tabs = page.getByRole('navigation', { name: 'Stream sections' });
  await expect(tabs.getByRole('link')).toHaveText([/^Overview/, /^Inputs/, /^Processing/, /^Transcoding/, /^DVR/, /^Outputs/, /^Settings/, /^Analysis/, /^Sessions/]);
  // The Overview shows live things only; the name and the other settings are on the Settings tab.
  await expect(page.getByLabel('Name', { exact: true })).toHaveCount(0);
  await tabs.getByRole('link', { name: /^Settings/ }).click();
  await expect(page).toHaveURL(/#\/streams\/demo\/settings$/);
  await expect(page.getByLabel('Name', { exact: true })).toHaveValue('Demo channel');
  await tabs.getByRole('link', { name: /^Overview/ }).click();
  // The big player, the media info and the traffic are on the Overview.
  await expect(page.getByRole('region', { name: /^Player: / })).toBeVisible();
  await expect(page.getByRole('region', { name: 'Media info', exact: true })).toBeVisible();
  await expect(page.getByRole('region', { name: 'Traffic' })).toBeVisible();
  // Duplicate is in the menu next to Restart and Turn off.
  await page.getByRole('button', { name: 'More actions' }).click();
  await expect(page.getByRole('menuitem', { name: 'Duplicate' })).toBeVisible();
});

test('the header says what state the stream is in; the picture plays on the Overview', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo');
  await expect(page.getByRole('status').filter({ hasText: /On air/ })).toBeVisible({ timeout: 30_000 });
  // Restart and Turn off at the top right; no Preview dialog: the player is on the Overview tab.
  await expect(page.getByRole('button', { name: 'Restart', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Turn off', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Preview', exact: true })).toHaveCount(0);
  await expect(page.getByRole('region', { name: /^Player: / })).toBeVisible();
});

test('old tab addresses open the new home of their content', async ({ page }) => {
  await login(page, 'admin');
  const moved: [string, RegExp][] = [
    ['epg', /#\/streams\/demo\/settings$/],
    ['access', /#\/streams\/demo\/outputs$/],
    ['cas', /#\/streams\/demo\/processing$/],
    ['archive', /#\/streams\/demo\/dvr$/],
    ['logs', /#\/streams\/demo\/analysis\?view=log$/],
    ['advanced', /#\/streams\/demo\/settings$/],
    ['config', /#\/streams\/demo\/settings$/],
  ];
  for (const [tab, url] of moved) {
    await page.goto(`/#/streams/demo/${tab}`);
    await expect(page).toHaveURL(url);
    await expect(page.getByRole('navigation', { name: 'Stream sections' })).toBeVisible();
  }
  // The log is the Log view of Analysis, filtered to the stream.
  await page.goto('/#/streams/demo/logs');
  await expect(page.getByRole('navigation', { name: 'Analysis views' }).getByRole('link', { name: 'Log' })).toHaveAttribute('aria-current', 'page');
});

test('every setting of a stream has a place: a key setting or the Advanced section of its tab', async ({ page }) => {
  const schema = JSON.parse(readFileSync(SCHEMA, 'utf8')) as { $defs: Record<string, { properties?: Record<string, unknown>; oneOf?: { properties: Record<string, { const?: string }> }[] }> };
  const top = Object.keys(schema.$defs.Stream.properties ?? {});
  expect(top.length).toBeGreaterThan(10);
  // Nothing in the placement table that the schema does not have (a rename would leave a stale entry).
  for (const key of Object.keys(STREAM_PLACEMENT)) expect(top, `placement of ${key}`).toContain(key);

  await login(page, 'admin');
  const header = new Set<string>();
  for (const tab of ['inputs', 'outputs', 'cluster', 'processing', 'transcoding', 'dvr', 'settings'] as const) {
    await page.goto(`/#/streams/demo/${tab}`);
    await expect(page.getByRole('navigation', { name: 'Stream sections' })).toBeVisible();
    // The Transcoding and DVR tabs of a stream that is neither transcoded nor recorded are one switch: they have no More options yet.
    if (tab !== 'transcoding' && tab !== 'dvr') await openAdvanced(page);
    for (const key of top) {
      const place = placementOf(key);
      if (place.tab !== tab) continue;
      if (place.area === 'header') {
        header.add(key);
        continue;
      }
      // A section of the page, a key setting or an Advanced group draws it; `processing` and `inputs`
      // are drawn as their parts, and `quality`, `dvr` and `cluster` as their own blocks.
      const parts = key === 'processing' ? '[data-setting^="processing."]' : key === 'inputs' || key === 'outputs' ? `section[aria-label="${key === 'inputs' ? 'Inputs' : 'Outputs'}"]` : `[data-setting="${key}"]`;
      await expect(page.locator(parts).first(), `${key} on ${tab}`).toBeAttached();
    }
  }
  // `enabled` is the Turn off / Turn on action at the top right of the header; turning off asks in a popup.
  expect([...header]).toEqual(['enabled']);
  await page.goto('/#/streams/demo');
  await page.getByRole('button', { name: 'Turn off', exact: true }).click();
  const off = page.getByRole('dialog', { name: /^Turn off .*\?$/ });
  await expect(off).toBeVisible();
  await off.getByRole('button', { name: 'Cancel' }).click();
  await expect(off).toBeHidden();

  // Every setting of a processing section is there too.
  await page.goto('/#/streams/demo/processing');
  await openAdvanced(page);
  const processing = Object.keys((schema.$defs.Processing.properties ?? {}) as object);
  for (const key of processing) await expect(page.locator(`[data-setting="processing.${key}"]`).first(), `processing.${key}`).toBeAttached();
});

test('the key fields of every input and output type exist in the schema and the rest is Advanced', () => {
  const schema = JSON.parse(readFileSync(SCHEMA, 'utf8')) as { $defs: Record<string, { oneOf: { properties: Record<string, { const?: string }> }[] }> };
  for (const [kind, def, keys] of [
    ['inputs', 'Input', INPUT_KEYS],
    ['outputs', 'Output', OUTPUT_KEYS],
  ] as const) {
    for (const variant of schema.$defs[def].oneOf) {
      const type = variant.properties.type.const as string;
      const props = Object.fromEntries(Object.keys(variant.properties).map((k) => [k, {}]));
      for (const key of keys[type] ?? []) expect(Object.keys(props), `${def} ${type} key field ${key}`).toContain(key);
      const split = splitKeys(kind, type, props);
      // The text overlay of a picture input is deliberately not offered in the dashboard (it stays valid in the config).
      const placed = new Set([...split.key, ...split.advanced, 'type', 'id', 'enabled', ...(split.descramble ? ['descramble'] : []), ...(def === 'Input' && type === 'image' ? ['text'] : [])]);
      for (const key of Object.keys(props)) expect(placed.has(key), `${def} ${type}.${key}`).toBe(true);
      // At most six key fields besides priority and stable mode: the drawer shows a few things, not the schema.
      expect(split.key.filter((k) => k !== 'priority' && k !== 'stable').length, `${def} ${type} key fields`).toBeLessThanOrEqual(6);
    }
  }
});

test('the drawer of an input and of an output draws every setting of its type', async ({ page }) => {
  const schema = JSON.parse(readFileSync(SCHEMA, 'utf8')) as { $defs: Record<string, { oneOf: { properties: Record<string, { const?: string }> }[] }> };
  const props = (def: string, type: string) => Object.keys(schema.$defs[def].oneOf.find((v) => v.properties.type.const === type)?.properties ?? {});
  await login(page, 'admin');
  for (const [tab, name, def, type] of [
    ['inputs', 'Edit input main', 'Input', 'file'],
    ['outputs', 'Edit output ts', 'Output', 'http_ts'],
  ] as const) {
    await page.goto(`/#/streams/demo/${tab}`);
    await page.getByRole('button', { name }).click();
    const d = drawer(page);
    await openAdvanced(page, d);
    for (const key of props(def, type)) {
      if (key === 'type' || key === 'enabled') continue;
      // Inputs and outputs have no id field: the dashboard numbers them.
      if (key === 'id') continue;
      await expect(d.locator(`[data-setting="${key}"]`).first(), `${def} ${type}.${key}`).toBeAttached();
    }
    await d.getByRole('button', { name: 'Done' }).click();
  }
});

test('stream page: playback addresses in the rows, sticky footer with Delete and a Save that waits for a change', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/outputs');
  const row = page.getByRole('listitem').filter({ hasText: 'HTTP-TS' }).first();
  await expect(row).toContainText('/play/demo');
  await expect(row.getByRole('button', { name: /^Copy the HTTP-TS address/ })).toBeVisible();

  const footer = page.getByRole('region', { name: 'Unsaved changes' });
  await expect(footer.getByRole('button', { name: 'Delete stream' })).toBeVisible();
  await expect(footer.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  await sectionTab(page, 'Settings').click();
  await page.getByLabel('Description', { exact: true }).fill('Typed in the e2e test');
  await expect(footer.getByRole('button', { name: 'Save', exact: true })).toBeEnabled();
  await footer.getByRole('button', { name: 'Discard' }).click();
  await footer.locator('[data-confirm-action]').click();
  await expect(footer.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();

  // The sessions of the stream are on the Sessions tab: the summary bar and, with nobody watching, its empty state.
  await sectionTab(page, 'Sessions').click();
  await expect(page.getByRole('region', { name: 'Summary' })).toBeVisible();
  await expect(page.getByText('Nobody is watching this stream.')).toBeVisible();
});

test('a stream made by the wizard: its UDP input and HLS output are on the Inputs and Outputs tabs', async ({ page }) => {
  await login(page, 'admin');
  await createStreamWithWizard(page, { source: { kind: 'udp', address: '127.0.0.1', port: 15000 }, name: 'E2E stream', id: 'e2e-new' });
  await expect(page).toHaveURL(/#\/streams\/e2e-new$/);
  const created = streamsInFile().find((s) => s.id === 'e2e-new');
  expect(created, 'the stream is in the config file').toBeTruthy();
  expect(created?.name).toBe('E2E stream');
  expect(created?.inputs[0]).toMatchObject({ type: 'udp', address: '127.0.0.1', port: 15000 });
  expect(created?.outputs?.some((o) => o.type === 'hls')).toBe(true);

  await sectionTab(page, 'Inputs').click();
  await expect(page.getByRole('region', { name: 'Inputs' }).getByRole('listitem').filter({ has: page.getByRole('button', { name: /^Edit input/ }) })).toContainText('udp://127.0.0.1:15000');
  await sectionTab(page, 'Outputs').click();
  await expect(page.getByRole('button', { name: /^Edit output/ })).toHaveCount(2);
});

test('secrets stay hidden and are kept when the stream is saved without touching them', async ({ page }) => {
  await login(page, 'admin');
  await createStreamWithWizard(page, { source: { kind: 'srt', host: '127.0.0.1', port: 19000 }, name: 'Secret stream', id: 'e2e-secret' });
  await page.goto('/#/streams/e2e-secret/inputs');
  await page.getByRole('button', { name: /^Edit input/ }).click();
  await drawer(page).getByLabel('Passphrase').fill('secret-passphrase-123');
  await drawer(page).getByRole('button', { name: 'Done' }).click();
  await reviewAndSave(page);
  await expect(page.getByText('Stream e2e-secret saved.')).toBeVisible();

  await page.goto('/#/streams/e2e-secret/inputs');
  await page.getByRole('button', { name: /^Edit input/ }).click();
  await expect(drawer(page).getByText('Stored. Kept unless you change it.')).toBeVisible();
  await expect(page.locator('input[type="password"]')).toHaveCount(0);
  await drawer(page).getByRole('button', { name: 'Done' }).click();
  await sectionTab(page, 'Settings').click();
  await page.getByLabel('Name', { exact: true }).fill('Secret keeper');
  await reviewAndSave(page);
  await expect(page.getByText('Stream e2e-secret saved.')).toBeVisible();
  const saved = streamsInFile().find((s) => s.id === 'e2e-secret') as unknown as { inputs: { passphrase?: string }[] };
  expect(saved.inputs[0].passphrase).toBe('secret-passphrase-123');
});

test('two browsers editing one stream: the second gets the conflict message and can re-apply', async ({ browser }) => {
  const first = await signedIn(browser, 'admin');
  const second = await signedIn(browser, 'admin');
  await first.goto('/#/streams/demo/settings');
  await second.goto('/#/streams/demo/settings');
  await expect(first.getByLabel('Name', { exact: true })).toHaveValue('Demo channel');
  await expect(second.getByLabel('Name', { exact: true })).toHaveValue('Demo channel');

  await first.getByLabel('Name', { exact: true }).fill('Renamed by the first');
  await reviewAndSave(first);
  await expect(first.getByText('Stream demo saved.')).toBeVisible();

  // The second browser is told that the config changed, without blocking the form.
  await expect(second.getByText('The configuration changed.')).toBeVisible();
  await second.bringToFront();
  await openAdvanced(second);
  await second.getByLabel('Description', { exact: true }).fill('Written by the second');
  await reviewAndSave(second);
  await expect(second.getByText('The configuration changed since you opened this page')).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'demo')?.description).toBeUndefined();

  await second.getByRole('button', { name: 'Reload and re-apply' }).click();
  // The review opens at once, against the latest version; the second browser looks at the form first.
  await expect(second.getByRole('dialog').getByRole('group', { name: 'Changes' })).toContainText('Written by the second');
  await second.getByRole('button', { name: 'Back to editing' }).click();
  await expect(second.getByLabel('Name', { exact: true })).toHaveValue('Renamed by the first');
  await openAdvanced(second);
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
  await page.goto('/#/streams/second/settings');
  // The id is shown as text with a Rename action, not as an always-editable field.
  await expect(page.getByLabel(/^ID/)).toHaveCount(0);
  const rename = page.getByRole('dialog', { name: 'Rename stream' });
  await page.getByRole('button', { name: 'Rename' }).click();

  // An id that is taken is refused before anything is sent.
  await rename.getByLabel('New ID').fill('demo');
  await expect(rename.getByText(/already exists/)).toBeVisible();
  await expect(rename.getByRole('button', { name: 'Rename' })).toBeDisabled();
  // The same rules as on create.
  await rename.getByLabel('New ID').fill('Bad Id');
  await rename.getByRole('button', { name: 'Rename' }).click();
  await reviewButton(page).click();
  await expect(page.getByText(/Not valid/).first()).toBeVisible();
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
  await page.getByRole('button', { name: 'Rename' }).click();
  await rename.getByLabel('New ID').fill('second-renamed');
  await rename.getByRole('button', { name: 'Rename' }).click();
  await expect(page.getByText(/Saving renames this stream/)).toBeVisible();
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

test('edit an output in its drawer: review the impact, save, and the live state stays on screen', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/outputs');
  await page.getByRole('button', { name: 'Edit output ts' }).click();
  const d = drawer(page);
  // The live state of the output sits on top of its own settings.
  await expect(d.locator('[data-output="ts"]')).toBeVisible();
  await expect(unsavedBar(page)).not.toContainText('unsaved change');

  await openAdvanced(page, d);
  await d.getByLabel(/^Max clients/).fill('7');
  await d.getByRole('button', { name: 'Done' }).click();
  await expect(unsavedBar(page)).toContainText('1 unsaved change');
  await reviewButton(page).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('max_clients');
  await confirmSave(page);
  await expect(page.getByText('Stream demo saved.')).toBeVisible();
  await expect.poll(() => (streamsInFile().find((s) => s.id === 'demo')?.outputs ?? [])[0]).toMatchObject({ max_clients: 7 });

  // Saving keeps the page and the live state; the bar goes away.
  await expect(unsavedBar(page)).not.toContainText('unsaved change');
  await page.getByRole('button', { name: 'Edit output ts' }).click();
  await openAdvanced(page, drawer(page));
  await expect(drawer(page).getByLabel(/^Max clients/)).toHaveValue('7');
  await expect(drawer(page).locator('[data-output="ts"]')).toBeVisible();
});

test('changes on two tabs are saved together in one request', async ({ page }) => {
  await login(page, 'admin');
  let puts = 0;
  page.on('request', (r) => {
    if (r.method() === 'PUT' && /\/api\/v1\/streams\/demo$/.test(r.url())) puts += 1;
  });
  await page.goto('/#/streams/demo/settings');
  await page.getByLabel('Name', { exact: true }).fill('Two tabs');
  await sectionTab(page, 'Outputs').click();
  await page.getByRole('button', { name: 'Edit output ts' }).click();
  await openAdvanced(page, drawer(page));
  await drawer(page).getByLabel(/^Max clients/).fill('9');
  await drawer(page).getByRole('button', { name: 'Done' }).click();

  await expect(unsavedBar(page)).toContainText('2 unsaved changes');
  // The tabs that hold changes carry a dot.
  await expect(sectionTab(page, 'Settings').getByRole('img', { name: 'unsaved changes' })).toBeVisible();
  await expect(sectionTab(page, 'Outputs').getByRole('img', { name: 'unsaved changes' })).toBeVisible();
  await expect(sectionTab(page, 'Inputs').getByRole('img', { name: 'unsaved changes' })).toHaveCount(0);

  await reviewAndSave(page);
  await expect(page.getByText('Stream demo saved.')).toBeVisible();
  expect(puts).toBe(1);
  const demo = streamsInFile().find((s) => s.id === 'demo') as unknown as { name: string; outputs: { max_clients: number }[] };
  expect(demo.name).toBe('Two tabs');
  expect(demo.outputs[0].max_clients).toBe(9);
});

test('inputs and outputs are added and removed in their tabs, and every write goes through the review dialog', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/e2e-new/inputs');
  // Add input: a guided flow (kind, where it comes from, check), the same source picker as the wizard.
  await page.getByRole('button', { name: 'Add input' }).click();
  const add = page.getByRole('dialog', { name: 'Add input' });
  await add.getByRole('radio', { name: /^UDP \/ multicast/ }).click();
  await add.getByLabel('Address').fill('127.0.0.1');
  await add.getByLabel('Port').fill('15001');
  await add.getByRole('button', { name: 'Next' }).click();
  await expect(add.getByLabel('Name')).toHaveCount(0);
  await add.getByRole('button', { name: 'Add input' }).click();
  await expect(page.getByRole('button', { name: /^Edit input/ })).toHaveCount(2);
  await expect(unsavedBar(page)).toContainText('1 unsaved change');
  // Nothing is written yet.
  expect(streamsInFile().find((s) => s.id === 'e2e-new')?.inputs).toHaveLength(1);
  await reviewButton(page).click();
  await expect(page.getByRole('dialog', { name: 'Review the changes' })).toBeVisible();
  await confirmSave(page);
  await expect(page.getByText('Stream e2e-new saved.')).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'e2e-new')?.inputs).toHaveLength(2);

  // Remove it again from its drawer.
  await page.getByRole('button', { name: /^Edit input 1$/ }).click();
  await drawer(page).getByRole('button', { name: 'Remove input' }).click();
  await page.locator('[data-confirm-action]').click();
  await reviewAndSave(page);
  await expect.poll(() => streamsInFile().find((s) => s.id === 'e2e-new')?.inputs.length).toBe(1);

  // Add output: a protocol picker, then the drawer of the new output.
  await sectionTab(page, 'Outputs').click();
  await page.getByRole('button', { name: 'Add output' }).click();
  await page.getByRole('dialog', { name: 'Add output' }).getByRole('radio', { name: /^DASH/ }).click();
  await expect(drawer(page)).toContainText('DASH output');
  await drawer(page).getByRole('button', { name: 'Done' }).click();
  await expect(page.getByRole('button', { name: /^Edit output/ })).toHaveCount(3);
});

test('discard throws the unsaved changes of every tab away', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/settings');
  const name = page.getByLabel('Name', { exact: true });
  const before = await name.inputValue();
  await name.fill('Throwaway');
  await expect(unsavedBar(page)).toBeVisible();
  await unsavedBar(page).getByRole('button', { name: 'Discard' }).click();
  await unsavedBar(page).locator('[data-confirm-action]').click();
  await expect(name).toHaveValue(before);
  await expect(unsavedBar(page)).not.toContainText('unsaved change');
});

test('leaving a page with unsaved changes asks first; moving between its tabs does not', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/settings');
  await page.getByLabel('Name', { exact: true }).fill('Unsaved name');
  let asked = '';
  page.once('dialog', (d) => {
    asked = d.message();
    void d.dismiss();
  });
  await page.getByRole('link', { name: 'Streams', exact: true }).first().click();
  await expect.poll(() => asked).toContain('Discard your unsaved changes');
  await expect(page).toHaveURL(/#\/streams\/demo\/settings$/);
  await expect(page.getByLabel('Name', { exact: true })).toHaveValue('Unsaved name');

  // Another tab of the same page is not leaving.
  asked = '';
  page.on('dialog', (d) => {
    asked = `unexpected: ${d.message()}`;
    void d.dismiss();
  });
  await sectionTab(page, 'Inputs').click();
  await expect(page).toHaveURL(/#\/streams\/demo\/inputs$/);
  await sectionTab(page, 'Settings').click();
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
  await expect(page.getByRole('button', { name: 'Add output' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await expect(unsavedBar(page)).toHaveCount(0);
  await expect(page.getByText(/can look at the configuration but not change it/)).toBeVisible();
  // The drawer of an output shows its settings as text.
  await page.getByRole('button', { name: 'Edit output ts' }).click();
  const d = drawer(page);
  await expect(d.locator('[data-output="ts"]')).toBeVisible();
  await expect(d).toContainText('Max clients');
  await expect(d.locator('input, select, textarea')).toHaveCount(0);
  await expect(d.getByRole('button', { name: 'Remove output' })).toHaveCount(0);
  await d.getByRole('button', { name: 'Done' }).click();

  await page.goto('/#/streams/demo/settings');
  await expect(page.getByLabel('Name', { exact: true })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Rename' })).toHaveCount(0);
  await expect(page.locator('main').getByText('Two tabs').first()).toBeVisible();
});

test('rename a stream from the Settings tab', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/e2e-new/settings');
  await page.getByRole('button', { name: 'Rename' }).click();
  const rename = page.getByRole('dialog', { name: 'Rename stream' });
  await rename.getByLabel('New ID').fill('e2e-new-renamed');
  await rename.getByRole('button', { name: 'Rename' }).click();
  await expect(page.getByText(/Saving renames this stream/)).toBeVisible();
  await reviewButton(page).click();
  await expect(page.getByRole('dialog').getByText(/e2e-new becomes e2e-new-renamed/)).toBeVisible();
  await confirmSave(page);
  await expect(page).toHaveURL(/#\/streams\/e2e-new-renamed$/);
  await expect.poll(() => streamsInFile().map((s) => s.id)).toContain('e2e-new-renamed');
  expect(streamsInFile().map((s) => s.id)).not.toContain('e2e-new');
});
