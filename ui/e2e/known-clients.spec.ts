// Known clients: naming the machines that pull streams. The Settings section (a calm form with the
// addresses checked while typing) and the Client column of the sessions list, against a real
// `gammity run`. A viewer on loopback stands in for the machine.
import { expect, test, type Page } from '@playwright/test';
import { writeFileSync } from 'node:fs';
import http from 'node:http';
import { join } from 'node:path';
import { CONFIG, RUN_DIR, configInFile, login, reviewAndSave } from './helpers';
import { pick } from './pick';

const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);

/** A client that keeps pulling the `demo` stream until it is destroyed. */
function viewer(query = ''): Promise<http.ClientRequest> {
  return new Promise((resolve) => {
    const request = http.get(`http://127.0.0.1:${port}/play/demo${query}`, (res) => {
      res.on('data', () => undefined);
      res.on('error', () => undefined);
      resolve(request);
    });
    request.on('error', () => undefined);
  });
}

const section = (page: Page) => page.getByRole('region', { name: 'Known clients', exact: true });

/** Types an address into the Addresses field of a known client row and confirms it with Enter. */
async function addAddress(page: Page, row: ReturnType<typeof section>, text: string) {
  const field = row.getByRole('textbox', { name: /^Addresses/ }).first();
  await field.fill(text);
  await field.press('Enter');
}

test('known clients: the settings section checks while typing and saves the list', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  const known = section(page);
  await expect(known).toBeVisible();

  await known.getByRole('button', { name: 'Add known client' }).click();
  const first = known.getByRole('region', { name: 'known client 1' });
  await first.getByLabel(/^Name/).fill('transcoder80');
  // A mistake is named at once, at the list of addresses it is in.
  await addAddress(page, first, '172.30.8');
  await expect(first.getByText('"172.30.8" is not an IP address or network.')).toBeVisible();
  await page.screenshot({ path: join(RUN_DIR, 'known-clients-invalid.png'), fullPage: true });
  await first.getByRole('button', { name: /^Remove entry 1 of Addresses/ }).click();
  await addAddress(page, first, '127.0.0.1');
  await expect(first.getByText(/is not an IP address/)).toHaveCount(0);

  // A second entry with the same name is refused at its name.
  await known.getByRole('button', { name: 'Add known client' }).click();
  const second = known.getByRole('region', { name: 'known client 2' });
  await second.getByLabel(/^Name/).fill('transcoder80');
  await addAddress(page, second, '192.168.30.0/28');
  await expect(second.getByText('is already used by the client above')).toBeVisible();
  await second.getByLabel(/^Name/).fill('DVR server');
  await addAddress(page, second, '2001:db8::/48');
  await expect(second.getByText(/already used/)).toHaveCount(0);
  await page.screenshot({ path: join(RUN_DIR, 'known-clients-settings.png'), fullPage: true });

  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect
    .poll(() => configInFile().settings?.known_clients)
    .toEqual([
      { name: 'transcoder80', match: ['127.0.0.1'] },
      { name: 'DVR server', match: ['192.168.30.0/28', '2001:db8::/48'] },
    ]);
});

test('known clients: a user agent list and the Any / All choice that shows with both lists', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  const known = section(page);
  // The first test left two clients behind: this one is a third, and goes again at the end.
  await known.getByRole('button', { name: 'Add known client' }).click();
  const row = known.getByRole('region', { name: 'known client 3' });
  await row.getByLabel(/^Name/).fill('Flussonic box');
  const agents = row.getByRole('textbox', { name: /^User agents/ }).first();
  await agents.fill('Flussonic');
  await agents.press('Enter');
  // One list only: nothing to choose between.
  const match = row.getByRole('combobox', { name: 'Match', exact: true });
  await expect(match).toHaveCount(0);
  await addAddress(page, row, '192.0.2.0/24');
  await expect(match).toBeVisible();
  await match.selectOption({ label: 'All of these' });
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect
    .poll(() => configInFile().settings?.known_clients?.[2])
    .toEqual({ name: 'Flussonic box', match: ['192.0.2.0/24'], user_agents: ['Flussonic'], combine: 'all' });

  // Take it away again: the specs after this one start from the two clients of the first test.
  await known.getByRole('button', { name: 'Remove known client 3' }).click();
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().settings?.known_clients?.length).toBe(2);
});

test('known clients: the sessions list names the machine, filters on it and follows a rename', async ({ page }) => {
  const request = await viewer();
  try {
    await login(page, 'operator');
    await page.goto('/#/sessions');
    const rows = page.locator('tbody tr.row').filter({ hasText: 'Demo channel' });
    const group = (name: string) => page.locator('tr.grp').filter({ hasText: name });
    await expect(rows).toHaveCount(1, { timeout: 20_000 });
    // Grouped by client: the group is the known name, with the address next to it.
    await expect(group('transcoder80')).toContainText('127.0.0.1');
    // The summary bar has a chip for the client.
    const chip = page.getByRole('button', { name: /^transcoder80/ });
    await expect(chip).toContainText('1 stream');
    // A flat list has the Client column, with the address under the name.
    await page.getByRole('button', { name: 'Flat list' }).click();
    await expect(rows.locator('td.c-client')).toContainText('transcoder80');
    await expect(rows.locator('td.c-client')).toContainText('127.0.0.1');
    await page.getByRole('button', { name: 'By client' }).click();

    // The filter lists the known clients that have sessions, and narrows by name.
    await page.getByRole('button', { name: /^Filters/ }).click();
    await pick(page, page.getByRole('combobox', { name: 'Client' }), 'transcoder80');
    await expect(rows).toHaveCount(1);
    await expect(chip).toHaveAttribute('aria-pressed', 'true');
    await page.getByRole('combobox', { name: 'Client' }).click();
    await page.getByRole('listbox').getByRole('option', { name: /All clients/ }).click();
    await expect(chip).toHaveAttribute('aria-pressed', 'false');

    // A chip filters the same way, and a second click lets go. The Filters popover is closed first: it
    // makes the page a little taller, and closing it under the pointer would move the chip away.
    await page.getByRole('button', { name: /^Filters/ }).click();
    await expect(page.getByRole('group', { name: 'Filters' })).toHaveCount(0);
    await chip.click();
    await expect(chip).toHaveAttribute('aria-pressed', 'true');
    await chip.click();
    await expect(chip).toHaveAttribute('aria-pressed', 'false');

    // The search finds it by name too.
    await page.getByRole('searchbox', { name: 'Search sessions' }).fill('transcoder80');
    await expect(rows).toHaveCount(1);
    await page.getByRole('searchbox', { name: 'Search sessions' }).fill('nobody');
    await expect(rows).toHaveCount(0);
    await page.getByRole('searchbox', { name: 'Search sessions' }).fill('');

    // The stream's own Sessions tab names the client too.
    await page.goto('/#/streams/demo/sessions');
    await expect(group('transcoder80')).toBeVisible({ timeout: 20_000 });

    // A new name in the config file relabels the open session; nothing restarts.
    const config = configInFile();
    config.settings.known_clients[0].name = 'transcoder81';
    writeFileSync(CONFIG, `${JSON.stringify(config, null, 2)}\n`);
    await expect(group('transcoder81')).toBeVisible({ timeout: 20_000 });
    const sessions = await page.evaluate(async () => (await (await fetch('/api/v1/sessions?client=transcoder81')).json()).data);
    expect(sessions).toHaveLength(1);
    // The stream kept running: still the one viewer of the same session.
    await expect(page.locator('tbody tr.row')).toHaveCount(1);
  } finally {
    request.destroy();
  }
});

test('known clients: take the list away again', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/access');
  const known = section(page);
  await known.getByRole('button', { name: 'Remove known client 2' }).click();
  await known.getByRole('button', { name: 'Remove known client 1' }).click();
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => configInFile().settings?.known_clients).toBeUndefined();
});

test('known clients: a name the client claims shows as claimed, below known clients and users', async ({ page }) => {
  const request = await viewer('?client=transcoder99');
  try {
    await login(page, 'operator');
    await page.goto('/#/sessions');
    const head = page.locator('tr.grp').filter({ hasText: 'transcoder99' });
    await expect(head).toContainText('(claimed)', { timeout: 20_000 });
    await page.screenshot({ path: join(RUN_DIR, 'known-clients-claimed.png'), fullPage: true });
  } finally {
    request.destroy();
  }
});
