// Settings: sections, the schema-driven forms, saving with the review dialog, users and the raw config.
import { expect, test, type Page } from './test';
import { PORT } from './worker';
import { readFileSync } from 'node:fs';
import { SCHEMA, configInFile, confirmSave, login, reviewAndSave, reviewButton, settingsMenu, signedIn, streamsInFile } from './helpers';

/** Replaces the `"name"` line that holds `from` by editing that line in CodeMirror (filling the whole text is fragile on a long config). */
async function renameLine(page: import('@playwright/test').Page, from: string, to: string) {
  await page.locator('.cm-line', { hasText: `"${from}"` }).first().click();
  await page.keyboard.press('End');
  await page.keyboard.press('Shift+Home');
  await page.keyboard.type(`"name": "${to}",`);
}

test('the JSON editor validates and saves with a diff', async ({ page }) => {
  // Five steps in a row (validate, invalid JSON, edit, save, a user round trip): a few seconds
  // normally, but well past the default 30 s when the machine is busy building.
  test.setTimeout(90_000);
  // CodeMirror only renders the lines in view: room for the whole config down to the streams.
  await page.setViewportSize({ width: 1280, height: 14_000 });
  await login(page, 'admin');
  await page.goto('/#/config');
  await expect(page).toHaveURL(/#\/settings\/backup\/json$/);
  await expect(page.locator('.cm-content')).toBeVisible();
  await page.getByRole('button', { name: 'Validate' }).click();
  await expect(page.getByText('The server accepts this config.')).toBeVisible();

  // Break the JSON: the page says so and offers no save.
  await page.locator('.cm-content').click();
  await page.keyboard.press('Control+End');
  await page.keyboard.press('Meta+End');
  await page.keyboard.type('}');
  await expect(page.getByText(/Not valid JSON/)).toBeVisible();
  await expect(page.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  await page.getByRole('button', { name: 'Revert edits' }).click();
  await expect(page.getByText(/Not valid JSON/)).toHaveCount(0);

  // Change a value: the review shows the line that changes, saving writes the file.
  const text = await page.locator('.cm-content').innerText();
  const current = streamsInFile().find((s) => s.id === 'demo')?.name ?? '';
  expect(text).toContain(current);
  await renameLine(page, current, 'Edited in the JSON editor');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByRole('dialog').getByRole('group', { name: 'Changes' })).toContainText('Edited in the JSON editor');
  await confirmSave(page);
  await expect(page.getByText(/Config saved/)).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'demo')?.name).toBe('Edited in the JSON editor');

  // Put the name back: the stream page specs that run after this one start from 'Demo channel'.
  await expect(page.locator('.cm-content')).toContainText('Edited in the JSON editor');
  await renameLine(page, 'Edited in the JSON editor', current);
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await confirmSave(page);
  await expect.poll(() => streamsInFile().find((s) => s.id === 'demo')?.name).toBe(current);
});

test('users: add, turn off and delete a user', async ({ page }) => {
  await login(page, 'admin');
  await page.getByRole('navigation', { name: 'Main menu' }).getByRole('link', { name: 'Settings', exact: true }).click();
  await settingsMenu(page).getByRole('link', { name: 'Access', exact: true }).click();
  await expect(page).toHaveURL(/#\/settings\/access$/);
  await expect(page.getByRole('heading', { name: 'Users', exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Add user' }).first().click();
  const form = page.getByRole('dialog', { name: 'Add user', exact: true });
  await form.getByLabel('User name').fill('e2e-temp');
  await form.getByLabel(/^Password/).fill('temporary-pass-1');
  await form.getByRole('button', { name: 'Add user' }).click();
  // Adding goes through the review: the entry as it will be stored, never the password.
  const addReview = page.getByRole('dialog', { name: 'Add user e2e-temp' });
  await expect(addReview.getByRole('group', { name: 'Changes' })).toContainText('"name": "e2e-temp"');
  await expect(addReview).not.toContainText('temporary-pass-1');
  await addReview.getByRole('button', { name: 'Add user' }).click();
  const row = page.getByRole('row').filter({ hasText: 'e2e-temp' });
  await expect(row).toBeVisible();
  await row.getByRole('button', { name: 'More for e2e-temp' }).click();
  await page.getByRole('menuitem', { name: 'Delete' }).click();
  const delReview = page.getByRole('dialog', { name: 'Delete e2e-temp' });
  await expect(delReview.getByRole('group', { name: 'Changes' })).toContainText('"name": "e2e-temp"');
  await delReview.getByRole('button', { name: 'Delete user' }).click();
  await expect(page.getByText('User e2e-temp deleted.')).toBeVisible();
  await expect(page.getByRole('row').filter({ hasText: 'e2e-temp' })).toHaveCount(0);
});

// A node of the schema, with `$ref` and `anyOf: [ref, null]` resolved to the definition.
function resolveNode(schema: any, node: any): any {
  if (node.$ref) return schema.$defs[node.$ref.replace('#/$defs/', '')];
  const ref = node.anyOf?.find((n: any) => n.$ref);
  return ref ? schema.$defs[ref.$ref.replace('#/$defs/', '')] : node;
}

test('every settings key has exactly one home in the Settings menu', async () => {
  const schema = JSON.parse(readFileSync(SCHEMA, 'utf8'));
  const { CLUSTER_SECTION, COVERED_OBJECTS, COVERED_TOP_LEVEL, HIDDEN_KEYS, SECTIONS, keysFor, managedKeys, homesOfTopLevel } = await import('../src/lib/settings');
  // The cluster keys have their form on the Cluster pages (CLUSTER_SECTION), which is not in the menu.
  const groups = [...SECTIONS, CLUSTER_SECTION].flatMap((s) => (s.groups ?? []).map((g) => ({ section: s.key, g })));

  // Every key of the config objects the forms cover is drawn by one group of one section.
  for (const name of COVERED_OBJECTS) {
    const keys = Object.keys(resolveNode(schema, schema.properties[name]).properties);
    const hidden = HIDDEN_KEYS[name] ?? [];
    for (const key of keys) {
      // A group on a deeper path (`settings.dvr`, `settings.geoip`) draws that child key itself, in as many sections as it has groups: one home per section.
      const deeper = groups.filter(({ g }) => g.path === `${name}.${key}`).map((h) => h.section);
      const homes = deeper.length > 0 ? [...new Set(deeper)] : groups.filter(({ g }) => g.path === name && keysFor(g, keys).includes(key)).map((h) => h.section);
      if (hidden.includes(key)) {
        expect(homes, `${name}.${key} is hidden but drawn in ${homes.join(', ')}`).toHaveLength(0);
        continue;
      }
      expect(homes, `${name}.${key} is drawn ${homes.length} times (${homes.join(', ')})`).toHaveLength(1);
    }
    // The `only` lists name every key themselves: the fallback for a new key is not hiding a gap.
    const childKeys = [...new Set(groups.filter(({ g }) => g.path.startsWith(`${name}.`)).map(({ g }) => g.path.slice(name.length + 1).split('.')[0]))];
    const named = [...groups.filter(({ g }) => g.path === name).flatMap(({ g }) => g.only ?? keys), ...childKeys, ...hidden];
    expect([...named].sort(), `named keys of ${name}`).toEqual([...keys].sort());
  }

  // The lists and pages that are top-level keys of their own.
  for (const key of COVERED_TOP_LEVEL) expect(homesOfTopLevel(key), `top-level key ${key}`).toHaveLength(1);

  // A whole object belongs to one section (only `settings` and `ui` are shared, key by key, checked above).
  const wanted = ['http', 'rtmp', 'rtsp', 'srt', 'logging', 'auth', 'users', 'api_tokens', 'drm', 'cas', 'softcam', 'descramble', 'epg', 'monitoring', 'link', 'cluster', 'hooks', 'webrtc'];
  for (const key of wanted) {
    const homes = [...SECTIONS, CLUSTER_SECTION].filter((s) => managedKeys(s).includes(key) || (s.owns ?? []).includes(key)).map((s) => s.key);
    expect(homes, `${key} is in sections ${homes.join(', ')}`).toHaveLength(1);
  }
  // Every top-level key of the schema is either one of those, a page of its own, or `settings`.
  const pagesOfTheirOwn = ['$schema', 'version', 'streams', 'multiplexes', 'adapters', 'transcoders', 'transcode_profiles', 'provisioning', 'settings', 'ui', 'nodes'];
  for (const key of Object.keys(schema.properties)) {
    expect(wanted.includes(key) || pagesOfTheirOwn.includes(key), `top-level key ${key} has no home`).toBe(true);
  }
});

test('settings: a vertical list of sections, a sticky save bar, and a question before leaving unsaved edits', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings');
  const menu = settingsMenu(page);
  for (const name of ['General', 'Network', 'HTTPS', 'Stream defaults', 'DVB & CAS', 'EPG', 'Access', 'DRM', 'Link & cluster', 'Alerts', 'Hooks', 'Storage & DVR', 'System', 'Backup & history']) {
    await expect(menu.getByRole('link', { name, exact: true })).toBeVisible();
  }
  await expect(menu.getByRole('link', { name: 'General', exact: true })).toHaveAttribute('aria-current', 'page');

  await menu.getByRole('link', { name: 'Network', exact: true }).click();
  await expect(page).toHaveURL(/#\/settings\/network$/);
  await expect(page.getByRole('heading', { name: 'Network', level: 2 })).toBeVisible();
  // The save bar is part of the page and stays in view while the form scrolls.
  await expect(page.getByRole('button', { name: 'Save', exact: true })).toBeInViewport();
  await page.mouse.wheel(0, 400);
  await expect(page.getByRole('button', { name: 'Save', exact: true })).toBeInViewport();

  // Each section keeps the settings most people never change under its own "More options".
  await expect(page.locator('button[aria-expanded]').filter({ hasText: /More options/ }).first()).toBeVisible();

  // Edit, then click another section: the page asks before it drops the edit.
  await page.goto('/#/settings/system');
  await page.getByLabel(/^Lines kept in the dashboard/).fill('4321');
  let asked = '';
  page.once('dialog', (d) => {
    asked = d.message();
    void d.dismiss();
  });
  await menu.getByRole('link', { name: 'Alerts', exact: true }).click();
  await expect.poll(() => asked).toContain('Discard your unsaved changes');
  await expect(page).toHaveURL(/#\/settings\/system$/);
});

test('settings: DVB & CAS shows the live state of softcams above their settings, and the list opens a new entry', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/dvb');
  // Live state first: a table of the softcams, or (none yet) an empty state with the next step.
  await expect(page.getByRole('table', { name: 'Softcams, live' }).or(page.getByText('No softcams yet.'))).toBeVisible();
  const list = page.getByRole('region', { name: 'Softcams', exact: true });
  await expect(list).toBeVisible();
  await list.getByRole('button', { name: 'Add softcam' }).click();
  await expect(page.getByRole('region', { name: /^softcam \d+$/ }).last()).toBeVisible();
});

test('save & test: shown only when the server has the test endpoint, and runs after saving', async ({ page }) => {
  const envelope = (data: unknown) => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'r2' }) });
  await login(page, 'admin');

  // Without the endpoint (a server that answers 404) the primary button is a plain Save.
  await page.route('**/api/v1/softcams/test', (route) => route.fulfill({ status: 404, body: '' }));
  await page.goto('/#/settings/dvb');
  await expect(page.getByRole('button', { name: 'Save', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Save & test' })).toHaveCount(0);
  await page.unroute('**/api/v1/softcams/test');

  // A server that has it: Save stays, Save & test is the primary button and tests the saved softcam.
  const posted: unknown[] = [];
  await page.route('**/api/v1/softcams/test', async (route) => {
    if (route.request().method() === 'OPTIONS') return route.fulfill({ status: 405, headers: { allow: 'POST' }, body: '' });
    posted.push(route.request().postDataJSON());
    return route.fulfill(envelope({ ok: true, summary: '3 ECM answered', details: [{ label: 'CAID', value: '7F01' }], latency_ms: 42 }));
  });
  // The saved config holds one softcam; saving is mocked so the real config file stays as it is.
  await page.route('**/api/v1/config', async (route) => {
    const method = route.request().method();
    if (method === 'PUT') return route.fulfill(envelope({ revision: 'r2' }));
    if (method !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    json.data.config.softcam = [{ id: 'cam1', type: 'newcamd', host: 'cam.invalid', port: 15050, user: 'u', password: 'p' }];
    return route.fulfill({ response, json });
  });
  await page.route('**/api/v1/config/plan', (route) => route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'not_found', message: 'no' } }) }));
  await page.reload();
  const card = page.getByRole('region', { name: 'softcam 1' });
  await expect(card).toBeVisible();
  await expect(page.getByRole('button', { name: 'Save & test' })).toBeVisible();
  await card.getByLabel(/^Host/).fill('cam2.invalid');
  await page.getByRole('button', { name: 'Save & test' }).click();
  await confirmSave(page);
  const results = page.getByRole('region', { name: 'Test results' });
  await expect(results).toContainText('Softcam cam1: test passed');
  await expect(results).toContainText('3 ECM answered');
  await expect(results).toContainText('7F01');
  await expect(results).toContainText('42 ms');
  expect(posted).toHaveLength(1);
  expect((posted[0] as { id: string }).id).toBe('cam1');
});

test('settings: change the log level and add an http listener, review the diff and save', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/system');
  await expect(page.getByRole('heading', { name: 'Logging', exact: true })).toBeVisible();
  await page.getByLabel(/^Level/).selectOption('debug');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByRole('dialog').getByRole('group', { name: 'Changes' })).toContainText('debug');
  await confirmSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().logging?.level).toBe('debug');

  await page.goto('/#/settings/network');
  await page.getByRole('region', { name: 'Listeners', exact: true }).getByRole('button', { name: 'Add listener' }).click();
  await page.getByRole('region', { name: 'listener 2' }).getByLabel(/^Bind/).fill(`127.0.0.1:${PORT + 19}`);
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect
    .poll(() => (configInFile().http.listeners as { bind: string }[]).map((l) => l.bind))
    .toEqual([`127.0.0.1:${PORT}`, `127.0.0.1:${PORT + 19}`]);
});

async function setFeature(page: Page, name: string, on: boolean) {
  const sw = page.getByRole('switch', { name, exact: true });
  await expect(sw).toBeVisible();
  if ((await sw.getAttribute('aria-checked')) !== String(on)) await sw.click();
  await expect(sw).toHaveAttribute('aria-checked', String(on));
}

test('settings: Features switches the Transcoded streams tab on and off', async ({ page }) => {
  await login(page, 'admin');
  const tab = page.getByRole('navigation', { name: 'Streams sections' }).getByRole('link', { name: 'Transcoded streams', exact: true });
  await page.goto('/#/streams');
  await expect(page.getByRole('navigation', { name: 'Streams sections' })).toBeVisible();
  await expect(tab).toHaveCount(0);

  await page.goto('/#/settings/features');
  await expect(page.getByRole('heading', { name: 'Features', level: 2 })).toBeVisible();
  await setFeature(page, 'Transcoded streams', true);
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => (configInFile().ui as { features?: { transcoders?: boolean } } | undefined)?.features?.transcoders).toBe(true);
  await page.goto('/#/streams');
  await expect(tab).toBeVisible();

  // Multiplexes: on by default; off writes `false` and hides the tab, unless the config has a multiplex (an earlier spec may have left one).
  const hasMux = ((configInFile().multiplexes as unknown[] | undefined)?.length ?? 0) > 0;
  const muxTab = page.getByRole('navigation', { name: 'Streams sections' }).getByRole('link', { name: 'Multiplexes', exact: true });
  await expect(muxTab).toBeVisible();
  await page.goto('/#/settings/features');
  await setFeature(page, 'Multiplexes', false);
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => (configInFile().ui as { features?: { multiplexes?: boolean } } | undefined)?.features?.multiplexes).toBe(false);
  await page.goto('/#/streams');
  await expect(tab).toBeVisible();
  if (hasMux) await expect(muxTab).toBeVisible();
  else await expect(muxTab).toHaveCount(0);
  await page.goto('/#/settings/features');
  await setFeature(page, 'Multiplexes', true);
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => (configInFile().ui as { features?: { multiplexes?: boolean } } | undefined)?.features?.multiplexes ?? true).toBe(true);

  // Switch Transcoders off again (the other tests expect no tab).
  await page.goto('/#/settings/features');
  await setFeature(page, 'Transcoded streams', false);
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => (configInFile().ui as { features?: { transcoders?: boolean } } | undefined)?.features?.transcoders ?? false).toBe(false);
  await page.goto('/#/streams');
  await expect(page.getByRole('navigation', { name: 'Streams sections' })).toBeVisible();
  await expect(tab).toHaveCount(0);
});

test('settings: an access backend keeps its secret when another field is edited', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  // Access backends sit under "More options" of Playback access.
  await page.getByRole('region', { name: 'Playback access' }).locator('button[aria-expanded]').filter({ hasText: /More options/ }).click();
  await page.getByRole('button', { name: 'Add backend' }).click();
  const card = page.getByRole('region', { name: 'backend 1' });
  await card.getByLabel(/^ID/).fill('e2e-auth');
  await card.getByLabel(/^URL/).fill('http://auth.invalid/check');
  await card.getByRole('button', { name: 'Add header' }).click();
  await card.getByLabel('Headers name 1').fill('Authorization');
  await card.locator('input[type="password"]').first().fill('Bearer e2e-backend-secret');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().auth.backends[0].headers.Authorization).toBe('Bearer e2e-backend-secret');

  // The server shows the stored secret as ***, and so does the form.
  const shown = await page.evaluate(async () => (await (await fetch('/api/v1/config')).json()).data.config.auth.backends[0].headers.Authorization);
  expect(shown).toBe('***');
  await page.reload();
  await expect(page.getByRole('region', { name: 'backend 1' }).getByText('Stored')).toBeVisible();

  // Another field changes; the placeholder goes back to the server and the stored value stays.
  await page.getByRole('region', { name: 'backend 1' }).getByLabel(/^Timeout/).fill('2500');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().auth.backends[0].timeout_ms).toBe(2500);
  expect(configInFile().auth.backends[0].headers.Authorization).toBe('Bearer e2e-backend-secret');
});

test('settings: two browsers, the second gets the conflict message and can re-apply', async ({ browser }) => {
  const first = await signedIn(browser, 'admin');
  const second = await signedIn(browser, 'admin');
  await first.goto('/#/settings/system');
  await second.goto('/#/settings/system');
  await expect(first.getByLabel(/^Level/)).toBeVisible();
  await expect(second.getByLabel(/^Level/)).toBeVisible();
  await first.getByLabel(/^Level/).selectOption('warn');
  await reviewAndSave(first);
  await expect(first.getByText(/^Saved \(/).last()).toBeVisible();

  await second.bringToFront();
  await second.getByLabel(/^Lines kept in the dashboard/).fill('777');
  await reviewAndSave(second);
  await expect(second.getByText('The configuration changed since you opened this form')).toBeVisible();
  await second.getByRole('button', { name: 'Reload and re-apply' }).click();
  // The review opens against the latest config: the other browser's level is in the form, only the ring size is the change.
  await expect(second.getByLabel(/^Level/)).toHaveValue('warn');
  await expect(second.getByLabel(/^Lines kept in the dashboard/)).toHaveValue('777');
  const review = second.getByRole('dialog');
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('777');
  await confirmSave(second);
  await expect(second.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().logging.level).toBe('warn');
  await expect.poll(() => configInFile().logging.ring_size).toBe(777);
  await first.context().close();
  await second.context().close();
});

test('settings: an observer sees the forms read-only', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/settings/system');
  await expect(page.getByRole('heading', { name: 'Logging', exact: true })).toBeVisible();
  await expect(page.getByLabel(/^Level/)).toBeDisabled();
  await expect(page.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await expect(page.getByText(/can look at the configuration but not change it/)).toBeVisible();
});

test('the review dialog names the impact the server plans, and falls back to the diff without it', async ({ page }) => {
  const envelope = (data: unknown) => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: '' }) });
  await login(page, 'admin');

  // A local change: one calm line, the button says what restarts.
  await page.route('**/api/v1/streams/demo/plan', (route) =>
    route.fulfill(
      envelope({
        base_revision: 'x',
        severity: 'local',
        summary: 'Only demo restarts briefly; all other channels keep running.',
        items: [{ kind: 'stream', id: 'demo', action: 'restart', severity: 'local', description: 'Name changes', interrupts: true, affected_streams: ['demo'], fields: ['name'] }],
      }),
    ),
  );
  await page.goto('/#/streams/demo/settings');
  await page.getByLabel('Name', { exact: true }).fill('Impact test');
  await reviewButton(page).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('Only demo restarts briefly; all other channels keep running.')).toBeVisible();
  await expect(dialog.getByRole('button', { name: 'Save and restart 1 channel' })).toBeVisible();
  await dialog.getByRole('button', { name: 'Back to editing' }).click();
  await expect(dialog).toBeHidden();
  // Leave the page without saving: the form asks first.
  page.once('dialog', (d) => void d.accept());

  // A wide change names the channels; a restart of the process says so loudly.
  await page.route('**/api/v1/config/plan', (route) =>
    route.fulfill(
      envelope({
        base_revision: 'x',
        severity: 'process_restart',
        summary: 'The HTTP listeners change; gammity has to restart.',
        items: [{ kind: 'section', id: 'http', action: 'restart', severity: 'process_restart', description: 'listeners', interrupts: true, affected_streams: ['demo', 'second'], fields: ['http.listeners'] }],
      }),
    ),
  );
  await page.goto('/#/settings/system');
  await page.getByLabel(/^Lines kept in the dashboard/).fill('1234');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(dialog.getByRole('alert').filter({ hasText: 'This change restarts gammity' })).toBeVisible();
  await expect(dialog.getByRole('button', { name: 'Save and restart gammity' })).toBeVisible();
  await dialog.getByRole('button', { name: 'Back to editing' }).click();

  // An older server without the plan endpoint: just the diff.
  await page.unroute('**/api/v1/config/plan');
  await page.route('**/api/v1/config/plan', (route) => route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'not_found', message: 'no' } }) }));
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(dialog.getByRole('group', { name: 'Changes' })).toContainText('1234');
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeVisible();
});

// ---- P6: Access, alerts, EPG, logs and the sign-in screens ---------------------------------------

const ok = (data: unknown) => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'r2' }) });

test('access: users show their two-factor state and an admin can reset it', async ({ page }) => {
  const users = [
    { name: 'ann', role: 'admin', enabled: true, allow: [], must_change_password: false, two_factor: true },
    { name: 'bob', role: 'observer', enabled: true, allow: [], must_change_password: false, two_factor: false },
  ];
  const reset: string[] = [];
  await page.route('**/api/v1/users', (route) => (route.request().method() === 'GET' ? route.fulfill(ok(users)) : route.continue()));
  await page.route('**/api/v1/users/*/2fa/reset', (route) => {
    reset.push(route.request().url());
    users[0].two_factor = false;
    return route.fulfill(ok({ name: 'ann', revision: 'r3' }));
  });
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  const table = page.getByRole('table').filter({ hasText: 'Two-factor' });
  await expect(table.getByRole('columnheader', { name: 'Two-factor' })).toBeVisible();
  await expect(table.getByRole('row').filter({ hasText: 'ann' })).toContainText('On');
  await expect(table.getByRole('row').filter({ hasText: 'bob' })).toContainText('Off');
  // Only the user who has it gets the reset.
  await table.getByRole('row').filter({ hasText: 'bob' }).getByRole('button', { name: 'More for bob' }).click();
  await expect(page.getByRole('menuitem', { name: 'Reset 2FA' })).toHaveCount(0);
  await page.keyboard.press('Escape');
  await page.mouse.click(5, 5);
  const row = table.getByRole('row').filter({ hasText: 'ann' });
  await row.getByRole('button', { name: 'More for ann' }).click();
  await page.getByRole('menuitem', { name: 'Reset 2FA' }).click();
  await page.locator('[data-confirm-action]').click();
  await expect(page.getByText('Two-factor authentication of ann is off.')).toBeVisible();
  expect(reset).toHaveLength(1);
  await expect(table.getByRole('row').filter({ hasText: 'ann' })).toContainText('Off');
});

test('access: the 2FA policy is a plain choice and the API token text is one Create token button, not the config', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  await expect(page.getByRole('heading', { name: 'Two-factor sign-in' })).toBeVisible();
  const policy = page.getByRole('combobox', { name: 'Two-factor sign-in' });
  await expect(policy).toHaveValue('off');
  await policy.selectOption('admins');
  await expect(page.getByText('You have unsaved changes.')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Create token' })).toHaveCount(1);
  await expect(page.getByRole('button', { name: 'Add API token' })).toHaveCount(0);
  await expect(page.getByText('only available in the raw JSON editor')).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'API tokens', exact: true })).toHaveCount(1);
});

test('alerts: every exporter has a test, its answer shows under the row', async ({ page }) => {
  const posted: unknown[] = [];
  await page.route('**/api/v1/monitoring', (route) =>
    route.fulfill(
      ok({
        exporters: [
          { id: 'hook', type: 'webhook', enabled: true, running: true, delivery: { sent: 3, failed: 0, dropped: 0, suppressed: 0 } },
          { id: 'influx', type: 'influxdb', enabled: true, running: true },
        ],
      }),
    ),
  );
  await page.route('**/api/v1/monitoring/test', async (route) => {
    if (route.request().method() === 'OPTIONS') return route.fulfill({ status: 405, headers: { allow: 'POST' }, body: '' });
    posted.push(route.request().postDataJSON());
    return route.fulfill(ok({ ok: true, summary: 'Connected', details: [{ label: 'Address', value: 'influx.invalid:8086' }], latency_ms: 12 }));
  });
  await page.route('**/api/v1/config', async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    json.data.config.monitoring = { exporters: [{ id: 'hook', type: 'webhook', url: 'https://hook.invalid/x' }, { id: 'influx', type: 'influxdb', url: 'http://influx.invalid:8086' }] };
    return route.fulfill({ response, json });
  });
  await login(page, 'admin');
  await page.goto('/#/settings/alerts');
  const status = page.getByRole('region', { name: 'Exporter status' });
  await expect(status.getByRole('button', { name: 'Send test through hook' })).toHaveText('Send test');
  await expect(status.getByRole('button', { name: 'Send test through influx' })).toHaveText('Test connection');
  await status.getByRole('button', { name: 'Send test through influx' }).click();
  await expect(status).toContainText('Exporter influx: test passed');
  await expect(status).toContainText('influx.invalid:8086');
  await expect(status).toContainText('12 ms');
  expect((posted[0] as { id: string }).id).toBe('influx');
});

test('epg: with no source the page teaches the next step; with sources it shows the health and maps a channel', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/epg');
  await expect(page.getByText('No EPG source.')).toBeVisible();
  await page.getByRole('link', { name: 'Add EPG source' }).click();
  await expect(page).toHaveURL(/#\/settings\/epg$/);
  await expect(page.getByRole('navigation', { name: 'Settings sections' })).toBeVisible();

  // Two sources, one failing: the health line says so; an unmapped channel offers "Map to stream".
  const source = (id: string, state: string) => ({
    id,
    kind: 'xmltv',
    location: `/tmp/${id}.xml`,
    state,
    refreshing: false,
    last_success: null,
    last_error: state === 'error' ? 'download failed' : null,
    last_error_at: state === 'error' ? new Date().toISOString() : null,
    warnings: [],
    channels: 1,
    events: 2,
  });
  await page.route('**/api/v1/epg/sources', (route) => route.fulfill(ok([source('good', 'ok'), source('bad', 'error')])));
  await page.route('**/api/v1/epg/exports', (route) => route.fulfill(ok([])));
  await page.route('**/api/v1/epg/channels**', (route) => route.fulfill(ok([{ id: 'news', source: 'good', names: [{ text: 'News' }], events: 2, now: null, next: null }])));
  await page.goto('/#/epg');
  await expect(page.getByRole('status', { name: 'Guide health' })).toContainText('2 sources: 1 failing');
  await expect(page.getByRole('link', { name: 'Manage sources' })).toBeVisible();
  await page.getByRole('button', { name: 'Map to stream' }).click();
  await expect(page.getByRole('dialog')).toContainText('Map News to a stream');
});

test('logs: a level control, a stream filter and a download', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/logs');
  const level = page.getByRole('group', { name: /^Level/ });
  await expect(level.getByRole('button', { name: 'Info', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await level.getByRole('button', { name: 'Error', exact: true }).click();
  await expect(level.getByRole('button', { name: 'Error', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await expect(page.getByLabel('Stream or adapter')).toBeVisible();
  await level.getByRole('button', { name: 'All', exact: true }).click();
  await expect(page.getByRole('log', { name: 'Log lines' })).toContainText('starting');
  const download = page.waitForEvent('download');
  await page.getByRole('button', { name: 'Download' }).click();
  expect((await download).suggestedFilename()).toBe('gammity-log.txt');
});

test('sign in: a second step for the code', async ({ page }) => {
  await page.route('**/api/v1/auth/login', (route) =>
    route.fulfill({ status: 401, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'two_factor_required', message: 'Enter the code.' } }) }),
  );
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible();
  await page.getByLabel('User name').fill('ann');
  await page.getByLabel('Password').fill('whatever-password-1');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('heading', { name: 'Enter your code' })).toBeVisible();
  await expect(page.getByLabel('Code from the authenticator app')).toBeVisible();
  // The name and password fields are gone while the code is asked; "Use another account" returns.
  await expect(page.getByLabel('User name')).toHaveCount(0);
  await page.getByRole('button', { name: 'Use another account' }).click();
  await expect(page.getByLabel('User name')).toBeVisible();
});

test('the strings of the UI contain no config paths (unit test over the source)', async () => {
  const { spawnSync } = await import('node:child_process');
  const run = spawnSync('node', ['--test', 'test/copy.test.ts'], { cwd: new URL('..', import.meta.url).pathname, encoding: 'utf8' });
  expect(run.status, run.stdout + run.stderr).toBe(0);
});
