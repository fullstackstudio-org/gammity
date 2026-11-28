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
  await expect(page.getByRole('link', { name: 'Edit', exact: true })).toBeVisible();
});

test('create a stream with a UDP input and an HLS output through the form', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByRole('link', { name: 'Add stream' }).click();
  await page.getByLabel(/^ID/).first().fill('e2e-new');
  await page.getByLabel('Name', { exact: true }).fill('E2E stream');

  await page.getByRole('tab', { name: 'Inputs' }).click();
  await page.getByLabel(/^Address/).fill('127.0.0.1');
  await page.getByLabel(/^Port/).fill('15000');

  await page.getByRole('tab', { name: 'Outputs' }).click();
  await page.getByLabel('Type of the new output').selectOption('hls');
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
  await page.getByRole('tab', { name: 'NIT and time' }).click();
  await page.getByLabel('Network ID').fill('8720');
  await page.getByLabel('Network name').fill('E2E net');

  await page.getByRole('tab', { name: 'Services' }).click();
  await page.getByRole('button', { name: 'Add service' }).click();
  await page.getByRole('button', { name: 'Add service' }).click();
  await page.locator('#svc-0-stream').selectOption('demo');
  await page.locator('#svc-1-stream').selectOption('second');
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
  await expect(page.getByRole('cell', { name: 'On air' })).toHaveCount(2, { timeout: 30_000 });
  await page.goto('/#/multiplexes');
  await expect(page.getByRole('row').filter({ hasText: 'E2E multiplex' })).toContainText('2 of 2 on air');

  // Remove the second service: the multiplex keeps running with one.
  await page.goto('/#/multiplexes/e2e-mux/edit');
  await page.getByRole('tab', { name: 'Services' }).click();
  await page.getByRole('button', { name: 'Remove service 2' }).click();
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(page.getByText('Multiplex e2e-mux saved.')).toBeVisible();
  await expect(page.getByRole('cell', { name: 'On air' })).toHaveCount(1, { timeout: 30_000 });
  expect(multiplexesInFile().find((m) => m.id === 'e2e-mux')?.services).toHaveLength(1);

  // The stream shows where it is used.
  await page.goto('/#/streams/demo');
  await expect(page.getByText('Used in multiplex')).toBeVisible();
});

test('secrets stay hidden and are kept when the form is saved without touching them', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await page.getByLabel(/^ID/).first().fill('e2e-secret');
  await page.getByRole('tab', { name: 'Inputs' }).click();
  await page.getByLabel('Type of input 1').selectOption('srt');
  await page.getByLabel(/^Mode/).selectOption('caller');
  await page.getByLabel('Host', { exact: true }).fill('127.0.0.1');
  await page.getByLabel(/^Port/).fill('19000');
  await page.getByLabel('Passphrase').fill('secret-passphrase-123');
  await page.getByRole('button', { name: 'Create stream' }).click();
  await expect(page.getByText('Stream e2e-secret created.')).toBeVisible();

  await page.goto('/#/streams/e2e-secret/edit');
  await page.getByRole('tab', { name: 'Inputs' }).click();
  await expect(page.getByText('Stored. Kept unless you change it.')).toBeVisible();
  await expect(page.locator('input[type="password"]')).toHaveCount(0);
  await page.getByRole('tab', { name: 'General' }).click();
  await page.getByLabel('Name', { exact: true }).fill('Secret keeper');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(page.getByText('Stream e2e-secret saved.')).toBeVisible();
  const saved = streamsInFile().find((s) => s.id === 'e2e-secret') as unknown as { inputs: { passphrase?: string }[] };
  expect(saved.inputs[0].passphrase).toBe('secret-passphrase-123');
});

test('server problems show at the field', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await page.getByLabel(/^ID/).first().fill('demo');
  await page.getByRole('tab', { name: 'Inputs' }).click();
  await page.getByLabel(/^Address/).fill('127.0.0.1');
  await page.getByRole('button', { name: 'Create stream' }).click();
  await page.getByRole('tab', { name: 'General' }).click();
  await expect(page.getByText('A stream with this id already exists.').first()).toBeVisible();
});

test('two browsers editing one stream: the second gets the conflict message and can re-apply', async ({ browser }) => {
  const first = await signedIn(browser, 'admin');
  const second = await signedIn(browser, 'admin');
  await first.goto('/#/streams/demo/edit');
  await second.goto('/#/streams/demo/edit');
  await expect(first.getByLabel('Name', { exact: true })).toHaveValue('Demo channel');
  await expect(second.getByLabel('Name', { exact: true })).toHaveValue('Demo channel');

  await first.getByLabel('Name', { exact: true }).fill('Renamed by the first');
  await first.getByRole('button', { name: 'Save changes' }).click();
  await expect(first.getByText('Stream demo saved.')).toBeVisible();

  // The second browser is told that the config changed, without blocking the form.
  await expect(second.getByText('The configuration changed.')).toBeVisible();
  await second.bringToFront();
  await second.getByLabel('Description', { exact: true }).fill('Written by the second');
  await second.getByRole('button', { name: 'Save changes' }).click();
  await expect(second.getByText('The configuration changed since you opened this form')).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'demo')?.description).toBeUndefined();

  await second.getByRole('button', { name: 'Reload and re-apply' }).click();
  await expect(second.getByLabel('Name', { exact: true })).toHaveValue('Renamed by the first');
  await expect(second.getByLabel('Description', { exact: true })).toHaveValue('Written by the second');
  await second.getByRole('button', { name: 'Save changes' }).click();
  await expect(second.getByText('Stream demo saved.')).toBeVisible();

  const demo = streamsInFile().find((s) => s.id === 'demo');
  expect(demo?.name).toBe('Renamed by the first');
  expect(demo?.description).toBe('Written by the second');
  await first.context().close();
  await second.context().close();
});

test('the JSON editor validates and saves with a diff', async ({ page }) => {
  // CodeMirror only renders the lines in view: room for the whole config down to the streams.
  await page.setViewportSize({ width: 1280, height: 1600 });
  await login(page, 'admin');
  await page.goto('/#/config');
  await expect(page.locator('.cm-content')).toBeVisible();
  await page.getByRole('button', { name: 'Validate' }).click();
  await expect(page.getByText('The server accepts this config.')).toBeVisible();

  // Break the JSON: the page says so and offers no save.
  await page.locator('.cm-content').click();
  await page.keyboard.press('Control+End');
  await page.keyboard.press('Meta+End');
  await page.keyboard.type('}');
  await expect(page.getByText(/Not valid JSON/)).toBeVisible();
  await expect(page.getByRole('button', { name: 'Review and save' })).toBeDisabled();
  await page.getByRole('button', { name: 'Revert edits' }).click();
  await expect(page.getByText(/Not valid JSON/)).toHaveCount(0);

  // Change a value: the review shows the line that changes, saving writes the file.
  const text = await page.locator('.cm-content').innerText();
  const current = streamsInFile().find((s) => s.id === 'demo')?.name ?? '';
  expect(text).toContain(current);
  await page.locator('.cm-content').fill(text.replace(current, 'Edited in the JSON editor'));
  await page.getByRole('button', { name: 'Review and save' }).click();
  await expect(page.getByRole('group', { name: 'Changes to the config' })).toContainText('Edited in the JSON editor');
  await page.getByRole('button', { name: 'Save config' }).click();
  await expect(page.getByText(/Config saved/)).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'demo')?.name).toBe('Edited in the JSON editor');
});

test('users: add, turn off and delete a user', async ({ page }) => {
  await login(page, 'admin');
  await page.getByRole('link', { name: 'Users', exact: true }).click();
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
