import { pick } from './pick';
import { expect, test, type Browser, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const CONFIG = join(here, '.run', 'config.json');
// The password serve.mjs gives the three test users.
const PASSWORD = 'e2e-password-1';

interface Stream {
  id: string;
  name?: string;
  description?: string;
  inputs: { type: string; id: string; address?: string; port?: number }[];
  outputs?: { type: string; id: string }[];
}

interface Multiplex {
  id: string;
  name?: string;
  tsid: number;
  onid: number;
  bitrate_kbps: number;
  services: { stream: string; service_id: number; lcn?: number }[];
}

function multiplexesInFile(): Multiplex[] {
  return (JSON.parse(readFileSync(CONFIG, 'utf8')) as { multiplexes?: Multiplex[] }).multiplexes ?? [];
}

function streamsInFile(): Stream[] {
  return (JSON.parse(readFileSync(CONFIG, 'utf8')) as { streams?: Stream[] }).streams ?? [];
}

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

/** The review dialog of a change: its confirm button starts with "Save" and may name the impact. */
async function confirmSave(page: Page) {
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: /^Save/ }).click();
}

/** The button that opens the review dialog: Save, on an entity page and in Settings. */
const reviewButton = (page: Page) => page.getByRole('button', { name: 'Save', exact: true });

async function reviewAndSave(page: Page) {
  await reviewButton(page).click();
  await confirmSave(page);
}

/** A tab of an entity page (a link in the tab bar under its title). */
const sectionTab = (page: Page, label: string) =>
  page.getByRole('navigation', { name: /sections$/ }).getByRole('link', { name: new RegExp(`^${label}`) });

function configInFile(): Record<string, any> {
  return JSON.parse(readFileSync(CONFIG, 'utf8'));
}

async function signedIn(browser: Browser, user: string) {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, user);
  return page;
}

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

test('the status pill sits in the header of every page', async ({ page }) => {
  await login(page, 'admin');
  const pill = page.getByRole('status', { name: 'Live numbers' });
  for (const route of ['/#/streams', '/#/overview', '/#/settings/general', '/#/streams/demo']) {
    await page.goto(route);
    await expect(pill).toContainText('Streams');
    await expect(pill).toContainText('Clients');
    await expect(pill).toContainText('Uptime');
    await expect(pill).toContainText(/In .*bit\/s.*Out .*bit\/s/);
  }
});

test('stream list: status chips with counts, sort, view toggles and the pagination footer', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  const rows = page.locator('tbody tr.row');
  await expect(rows.first()).toBeVisible();
  const total = await rows.count();
  await expect(page.getByText(new RegExp(`^1.${total} of ${total}$`))).toBeVisible();

  const chips = page.getByRole('group', { name: 'Filter by status' });
  for (const name of ['Online', 'Waiting', 'Disabled', 'Error']) {
    await expect(chips.getByRole('button', { name: new RegExp(`^${name} \\(\\d+\\)$`) })).toBeVisible();
  }
  // A chip filters; the same chip again turns the filter off.
  await chips.getByRole('button', { name: /^Error/ }).click();
  await expect(chips.getByRole('button', { name: /^Error/ })).toHaveAttribute('aria-pressed', 'true');
  expect(await rows.count()).toBeLessThanOrEqual(total);
  await chips.getByRole('button', { name: /^Error/ }).click();
  await expect(rows).toHaveCount(total);

  await page.getByLabel('Sort by').selectOption('name');
  await expect(page.getByRole('button', { name: /^Ascending|^Descending/ })).toBeVisible();
  await page.getByLabel('Sort by').selectOption('config');

  await page.getByLabel('Per page').selectOption('25');
  await page.getByRole('button', { name: 'Compact list' }).click();
  await expect(page.getByRole('button', { name: 'Compact list' })).toHaveAttribute('aria-pressed', 'true');
  await page.getByRole('button', { name: 'Grid' }).click();
  await expect(page.locator('.raster')).toBeVisible();
  await page.getByRole('button', { name: 'List', exact: true }).click();
  await expect(rows.first()).toBeVisible();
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
  await page.getByRole('link', { name: 'Overview', exact: true }).click();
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

test('create a multiplex from two streams, see it run and remove a service', async ({ page }) => {
  await login(page, 'admin');
  await page.getByRole('link', { name: 'Multiplexes', exact: true }).click();
  await expect(page.getByText('No multiplexes yet.')).toBeVisible();
  await page.getByRole('link', { name: 'Add multiplex' }).click();
  await page.getByLabel(/^ID/).first().fill('e2e-mux');
  await page.getByLabel('Name', { exact: true }).fill('E2E multiplex');
  await page.getByLabel(/^TSID/).fill('1001');
  await page.getByLabel(/^ONID/).fill('8720');

  // The NIT needs a network.
  await sectionTab(page, 'Delivery & SI').click();
  await page.getByLabel('Network ID').fill('8720');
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

  await page.getByRole('button', { name: 'Create multiplex' }).click();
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

test('the JSON editor validates and saves with a diff', async ({ page }) => {
  // Five steps in a row (validate, invalid JSON, edit, save, a user round trip): a few seconds
  // normally, but well past the default 30 s when the machine is busy building.
  test.setTimeout(90_000);
  // CodeMirror only renders the lines in view: room for the whole config down to the streams.
  await page.setViewportSize({ width: 1280, height: 1600 });
  await login(page, 'admin');
  await page.goto('/#/config');
  await expect(page).toHaveURL(/#\/settings\/json$/);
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
  await page.locator('.cm-content').fill(text.replace(current, 'Edited in the JSON editor'));
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByRole('dialog').getByRole('group', { name: 'Changes' })).toContainText('Edited in the JSON editor');
  await confirmSave(page);
  await expect(page.getByText(/Config saved/)).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'demo')?.name).toBe('Edited in the JSON editor');
});

test('users: add, turn off and delete a user', async ({ page }) => {
  await login(page, 'admin');
  await page.getByRole('navigation', { name: 'Main menu' }).getByRole('link', { name: 'Config', exact: true }).click();
  await page.getByRole('navigation', { name: 'Config sections' }).getByRole('link', { name: 'Auth', exact: true }).click();
  await page.getByRole('navigation', { name: 'Settings categories' }).getByRole('link', { name: 'Users', exact: true }).click();
  await expect(page).toHaveURL(/#\/settings\/users$/);
  await page.getByRole('button', { name: 'Add user' }).first().click();
  await page.getByLabel('User name').fill('e2e-temp');
  await page.getByLabel('Password', { exact: true }).fill('temporary-pass-1');
  await page.getByRole('button', { name: 'Add user' }).last().click();
  const row = page.getByRole('row').filter({ hasText: 'e2e-temp' });
  await expect(row).toBeVisible();
  await row.getByRole('button', { name: 'Delete' }).click();
  await row.getByRole('button', { name: 'Yes' }).click();
  await expect(page.getByText('User e2e-temp deleted.')).toBeVisible();
  await expect(page.getByRole('row').filter({ hasText: 'e2e-temp' })).toHaveCount(0);
});

test('an observer sees no editing controls', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/streams');
  await expect(page.getByRole('link', { name: 'Add stream' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Users', exact: true })).toHaveCount(0);
  await page.goto('/#/settings/access');
  await expect(page.getByRole('navigation', { name: 'Settings categories' }).getByRole('link', { name: 'Users', exact: true })).toHaveCount(0);
  await expect(page.getByRole('navigation', { name: 'Config sections' }).getByRole('link', { name: 'Import', exact: true })).toHaveCount(0);
  await page.goto('/#/multiplexes');
  await expect(page.getByRole('link', { name: 'Add multiplex' })).toHaveCount(0);
  await page.goto('/#/streams');
  await page.goto('/#/streams/demo');
  await expect(page.getByRole('heading', { name: /Edited in the JSON editor|Renamed by the first|Demo channel/ })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Edit', exact: true })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Delete' })).toHaveCount(0);
});

test('mosaic: every stream on the wall, full screen hides the chrome', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/mosaic');
  await expect(page.getByRole('heading', { name: 'Mosaic' })).toBeVisible();
  // Earlier tests rename the demo stream: find the tiles by their links.
  const wall = page.locator('main');
  await expect(wall.locator('a[href="#/streams/demo"]')).toBeVisible();
  await expect(wall.getByRole('link', { name: /Second channel/ })).toBeVisible();
  await page.getByLabel('Columns').selectOption('2');
  await page.getByRole('button', { name: 'Full screen' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeHidden();
  await expect(wall.locator('a[href="#/streams/demo"]')).toBeVisible();
  await page.getByRole('button', { name: 'Leave full screen' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
  // A wall screen opens the kiosk mode straight from the URL.
  await page.goto('/#/mosaic?kiosk=1');
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeHidden();
});

test('server switcher: show another server over CORS and list all servers', async ({ page }) => {
  await login(page, 'admin');
  const switcher = page.getByLabel('Server');
  await expect(switcher).toBeVisible();
  await switcher.selectOption('mirror');
  await expect(page.getByText('Showing mirror')).toBeVisible();
  await page.getByRole('link', { name: 'Streams', exact: true }).first().click();
  await expect(page.getByRole('row').filter({ hasText: 'Second channel' })).toBeVisible();
  await expect(page.getByRole('status').filter({ hasText: 'Live' }).first()).toBeVisible();

  await switcher.selectOption({ label: 'All servers…' });
  await expect(page.getByRole('heading', { name: 'All servers' })).toBeVisible();
  const mirror = page.getByRole('row').filter({ hasText: 'mirror' });
  await expect(mirror).toContainText('Reachable');
  await expect(mirror).toContainText('Shown');
  await page.getByRole('row').filter({ hasText: 'This server' }).getByRole('button', { name: 'Show' }).click();
  await expect(switcher).toHaveValue('');
});

for (const role of ['operator', 'observer']) {
  test(`an ${role} gets no token for another server but sees the overview and can paste one`, async ({ page }) => {
    await login(page, role);
    const servers = await page.evaluate(async () => (await (await fetch('/api/v1/servers')).json()).data);
    expect(servers[0].name).toBe('mirror');
    expect(servers[0].has_token).toBe(true);
    expect(servers[0].token).toBeUndefined();
    const switcher = page.getByLabel('Server');
    await switcher.selectOption({ label: 'All servers…' });
    await expect(page.getByRole('heading', { name: 'All servers' })).toBeVisible();
    await expect(page.getByRole('row').filter({ hasText: 'mirror' })).toContainText('Reachable');
    // Choosing the server asks for a token instead of showing it.
    await switcher.selectOption('mirror');
    await expect(page.getByLabel('API token', { exact: true })).toBeVisible();
  });
}

// ---- Settings area -------------------------------------------------------------------------

const settingsMenu = (page: Page) => page.getByRole('navigation', { name: 'Settings categories' });

test('navigation: the rail holds the sections, the tabs the pages, old addresses redirect', async ({ page }) => {
  await login(page, 'admin');
  // Streams is the start page.
  await expect(page).toHaveURL(/#\/streams$|\/$/);
  const rail = page.getByRole('navigation', { name: 'Main menu' });
  for (const name of ['Streams', 'Statistics', 'Config', 'DVB adapters', 'Mosaic', 'EPG', 'CAS', 'Logs']) {
    await expect(rail.getByRole('link', { name, exact: true })).toBeVisible();
  }
  for (const name of ['Users', 'System', 'Multiplexes', 'Sessions', 'Overview']) {
    await expect(rail.getByRole('link', { name, exact: true })).toHaveCount(0);
  }
  // Every other page is a tab of its section.
  const tabs = (label: string) => page.getByRole('navigation', { name: label });
  await expect(tabs('Streams sections').getByRole('link', { name: 'Multiplexes' })).toBeVisible();
  await expect(tabs('Streams sections').getByRole('link', { name: 'DVB adapters' })).toBeVisible();
  await rail.getByRole('link', { name: 'Statistics', exact: true }).click();
  for (const name of ['Overview', 'Live sessions', 'Statistics']) {
    await expect(tabs('Statistics sections').getByRole('link', { name, exact: true })).toBeVisible();
  }
  await rail.getByRole('link', { name: 'Config', exact: true }).click();
  for (const name of ['Settings', 'Auth', 'Events / webhooks', 'Integrations', 'Config editor', 'Import']) {
    await expect(tabs('Config sections').getByRole('link', { name, exact: true })).toBeVisible();
  }
  // The rail expands to show its labels.
  await rail.getByRole('link', { name: 'Streams', exact: true }).click();
  await page.getByRole('button', { name: 'Expand the menu' }).click();
  await expect(page.getByRole('button', { name: 'Collapse the menu' })).toHaveAttribute('aria-expanded', 'true');
  await page.getByRole('button', { name: 'Collapse the menu' }).click();

  for (const [old, now] of [
    ['users', 'users'],
    ['config', 'json'],
    ['system', 'system'],
  ]) {
    await page.goto(`/#/${old}`);
    await expect(page).toHaveURL(new RegExp(`#/settings/${now}$`));
  }
  // Logs is a page of its own again: its address works as it is.
  await page.goto('/#/logs');
  await expect(page).toHaveURL(/#\/logs$/);
  await expect(page.getByRole('heading', { name: 'Logs', exact: true })).toBeVisible();
  await page.goto('/#/softcams');
  await expect(page.getByRole('heading', { name: 'Conditional access' })).toBeVisible();
  await expect(rail.getByRole('link', { name: 'CAS', exact: true })).toHaveAttribute('aria-current', 'page');
  // The settings of the softcams and CA systems sit under Config > Integrations.
  await page.goto('/#/settings/cas');
  await expect(settingsMenu(page).getByRole('link', { name: 'Conditional access' })).toHaveAttribute('aria-current', 'page');
});

test('every key of the covered config objects is drawn by some settings group', async () => {
  const schema = JSON.parse(readFileSync(join(here, '..', '..', 'schema', 'gammity.schema.json'), 'utf8'));
  const { COVERED_OBJECTS, MENU, keysFor } = await import('../src/lib/settings');
  const resolve = (node: any): any => (node.$ref ? schema.$defs[node.$ref.replace('#/$defs/', '')] : (node.anyOf?.map((n: any) => n.$ref).filter(Boolean)[0] ? schema.$defs[node.anyOf.find((n: any) => n.$ref).$ref.replace('#/$defs/', '')] : node));
  const groups = MENU.flatMap((m) => m.sections).flatMap((sec) => sec.groups ?? []);
  for (const name of COVERED_OBJECTS) {
    const keys = Object.keys(resolve(schema.properties[name]).properties);
    const drawn = new Set(groups.filter((g) => g.path === name).flatMap((g) => keysFor(g, keys)));
    expect([...drawn].sort(), `keys of ${name}`).toEqual([...keys].sort());
  }
});

test('settings: change the log level and add an http listener, review the diff and save', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/logging');
  await expect(page.getByRole('heading', { name: 'Logging', exact: true })).toBeVisible();
  await page.getByLabel(/^Level/).selectOption('debug');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByRole('dialog').getByRole('group', { name: 'Changes' })).toContainText('debug');
  await confirmSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().logging?.level).toBe('debug');

  await page.goto('/#/settings/http');
  await page.getByRole('button', { name: 'Add listener' }).click();
  await page.getByRole('region', { name: 'listener 2' }).getByLabel(/^Bind/).fill('127.0.0.1:18099');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect
    .poll(() => (configInFile().http.listeners as { bind: string }[]).map((l) => l.bind))
    .toEqual(['127.0.0.1:18080', '127.0.0.1:18099']);
});

test('settings: an access backend keeps its secret when another field is edited', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  await page.getByRole('button', { name: 'Add backend' }).click();
  const card = page.getByRole('region', { name: 'backend 1' });
  await card.getByLabel(/^ID/).fill('e2e-auth');
  await card.getByLabel(/^URL/).fill('http://auth.invalid/check');
  await card.getByRole('button', { name: 'Add entry' }).click();
  await card.getByLabel('Headers name 1').fill('Authorization');
  await card.locator('input[type="password"]').fill('Bearer e2e-backend-secret');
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

test('settings: revoked tokens can be added, and a removal asks for the others again', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  const tokens = page.getByRole('group', { name: 'Revoked tokens' });
  await tokens.getByPlaceholder('Add a token').fill('revoked-one');
  await tokens.getByRole('button', { name: 'Add', exact: true }).click();
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().auth.token_deny).toEqual(['revoked-one']);

  // Adding another keeps the stored one (the server restores it by position).
  await tokens.getByPlaceholder('Add a token').fill('revoked-two');
  await tokens.getByRole('button', { name: 'Add', exact: true }).click();
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().auth.token_deny).toEqual(['revoked-one', 'revoked-two']);

  // Removing the first one: the other cannot be matched any more and has to be typed again.
  await tokens.getByRole('button', { name: 'Remove Revoked tokens 1' }).click();
  await expect(tokens.getByText(/needs typing again/)).toBeVisible();
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByText('Type this value again or remove the row.').first()).toBeVisible();
  await tokens.getByRole('textbox', { name: 'Revoked tokens 1' }).fill('revoked-two');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().auth.token_deny).toEqual(['revoked-two']);
});

test('settings: two browsers, the second gets the conflict message and can re-apply', async ({ browser }) => {
  const first = await signedIn(browser, 'admin');
  const second = await signedIn(browser, 'admin');
  await first.goto('/#/settings/logging');
  await second.goto('/#/settings/logging');
  await expect(first.getByLabel(/^Level/)).toBeVisible();
  await expect(second.getByLabel(/^Level/)).toBeVisible();
  await first.getByLabel(/^Level/).selectOption('warn');
  await reviewAndSave(first);
  await expect(first.getByText(/^Saved \(/).last()).toBeVisible();

  await second.bringToFront();
  await second.getByLabel(/^Ring size/).fill('777');
  await reviewAndSave(second);
  await expect(second.getByText('The configuration changed since you opened this form')).toBeVisible();
  await second.getByRole('button', { name: 'Reload and re-apply' }).click();
  await expect(second.getByLabel(/^Level/)).toHaveValue('warn');
  await expect(second.getByLabel(/^Ring size/)).toHaveValue('777');
  await reviewAndSave(second);
  await expect(second.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().logging.level).toBe('warn');
  await expect.poll(() => configInFile().logging.ring_size).toBe(777);
  await first.context().close();
  await second.context().close();
});

test('settings: an observer sees the forms read-only', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/settings/logging');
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
  await page.goto('/#/streams/demo');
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
  await page.goto('/#/settings/logging');
  await page.getByLabel(/^Ring size/).fill('1234');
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
  await page.getByLabel('Kind of adapter').selectOption('ci');
  await expect(sectionTab(page, 'Tuning')).toHaveCount(0);
  await page.getByLabel(/^ID/).first().fill('ci-test');
  await pick(page, page.getByLabel(/^Multiplex to descramble/), /^e2e-mux\b/);
  await page.getByLabel(/^Device/).first().fill('1');
  await page.getByLabel(/^CA delay/).fill('3');
  await page.getByRole('button', { name: 'Create adapter' }).click();
  await expect.poll(() => sent).not.toBeNull();
  const body = sent as unknown as Record<string, any>;
  expect(body.type).toBe('ci');
  expect(body.multiplex).toBe('e2e-mux');
  expect(body.ci.device).toBe(1);
  expect(body.ci.ca_delay_s).toBe(3);
  expect(body.tune).toBeUndefined();
});

test('tab bars do not scroll vertically', async ({ page }) => {
  await login(page, 'admin');
  for (const route of ['/#/streams/demo', '/#/streams/demo/inputs', '/#/streams/demo/outputs', '/#/streams/+new', '/#/adapters', '/#/multiplexes', '/#/epg', '/#/cas']) {
    await page.goto(route);
    await page.waitForTimeout(400);
    const bad = await page.evaluate(() =>
      [...document.querySelectorAll<HTMLElement>('.tabs, [role="tablist"], nav[aria-label$="sections"]')]
        .filter((el) => el.scrollHeight > el.clientHeight)
        .map((el) => `${el.className} ${el.scrollHeight}>${el.clientHeight}`),
    );
    expect(bad, route).toEqual([]);
  }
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

// ---- Editing in place on the pages of a stream and a multiplex ---------------------------------

/** The bar at the bottom that counts the unsaved changes of all tabs. */
const unsavedBar = (page: Page) => page.getByRole('region', { name: 'Unsaved changes' });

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
  await page.goto('/#/multiplexes/e2e-mux/services');
  await expect(page.locator('[data-service]').first().locator('input, select')).toHaveCount(0);
});

test('the old editor addresses open the page of the entity', async ({ page }) => {
  await login(page, 'admin');
  for (const [old, now] of [
    ['/#/streams/demo/edit', /#\/streams\/demo$/],
    ['/#/multiplexes/e2e-mux/edit', /#\/multiplexes\/e2e-mux$/],
    ['/#/adapters/t1/edit', /#\/adapters\/t1$/],
  ] as const) {
    await page.goto(old);
    await expect(page).toHaveURL(now);
  }
  await page.goto('/#/streams/demo');
  await expect(page.getByLabel('Name', { exact: true })).toBeVisible();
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
