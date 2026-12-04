// The shell: the rail, the status pill, navigation and old addresses, the server switcher, roles.
import { expect, test } from '@playwright/test';
import { login, settingsMenu } from './helpers';

test('navigation: the rail holds the sections, the tabs the pages, Overview is the start page', async ({ page }) => {
  await login(page, 'admin');
  // Overview answers "what is broken", so it is where the dashboard opens.
  await expect(page).toHaveURL(/#\/overview$|\/$/);
  const rail = page.getByRole('navigation', { name: 'Main menu' });
  for (const name of ['Overview', 'Streams', 'DVB', 'Sessions', 'EPG', 'Logs', 'Nodes', 'Settings']) {
    await expect(rail.getByRole('link', { name, exact: true }).first()).toBeAttached();
  }
  // Mosaic is a feature that is off by default (ui.features.mosaic): no rail item, but the page
  // is still reachable by address.
  await expect(rail.getByRole('link', { name: 'Mosaic', exact: true })).toHaveCount(0);
  for (const name of ['Users', 'System', 'Multiplexes', 'Statistics', 'Config', 'CAS', 'DVB adapters']) {
    await expect(rail.getByRole('link', { name, exact: true })).toHaveCount(0);
  }
  await expect(rail.getByRole('link', { name: 'Overview', exact: true })).toHaveAttribute('aria-current', 'page');
  // Nodes is always listed; Cluster and Servers are no items of their own any more.
  await expect(rail.getByRole('link', { name: 'Nodes', exact: true })).toBeVisible();
  await expect(rail.getByRole('link', { name: 'Cluster', exact: true })).toHaveCount(0);

  // Every other page is a tab of its section.
  const tabs = (label: string) => page.getByRole('navigation', { name: label });
  await rail.getByRole('link', { name: 'Streams', exact: true }).click();
  for (const name of ['Streams', 'Multiplexes']) {
    await expect(tabs('Streams sections').getByRole('link', { name, exact: true })).toBeVisible();
  }
  // The Transcoders tab is a feature that is off by default (and this config has no shared transcoder),
  // but the page itself is still reachable by address, and shows its tab while open.
  await expect(tabs('Streams sections').getByRole('link', { name: 'Transcoded streams', exact: true })).toHaveCount(0);
  await page.goto('/#/transcoders');
  await expect(tabs('Streams sections').getByRole('link', { name: 'Transcoded streams', exact: true })).toBeVisible();
  await expect(rail.getByRole('link', { name: 'Streams', exact: true })).toHaveAttribute('aria-current', 'page');

  // The name of the page is the name of the rail item and of its tab (B5).
  await rail.getByRole('link', { name: 'Sessions', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Sessions', exact: true, level: 1 })).toBeVisible();
  for (const name of ['Live', 'Statistics']) {
    await expect(tabs('Sessions sections').getByRole('link', { name, exact: true })).toBeVisible();
  }
  await tabs('Sessions sections').getByRole('link', { name: 'Statistics', exact: true }).click();
  await expect(page).toHaveURL(/#\/sessions\/statistics$/);
  await expect(page.getByRole('heading', { name: 'Sessions', exact: true, level: 1 })).toBeVisible();

  await rail.getByRole('link', { name: 'DVB', exact: true }).click();
  await expect(page).toHaveURL(/#\/adapters$/);

  // The active item carries a navy bar on the left edge (as in the Settings menu), no filled box.
  // (polled: the bar fades in over 120ms; the pointer moves off the item so no hover tint shows)
  await page.mouse.move(700, 400);
  await expect
    .poll(() =>
      rail.getByRole('link', { name: 'DVB', exact: true }).evaluate((el) => {
        const b = getComputedStyle(el, '::before');
        return { width: b.width, bg: b.backgroundColor, fill: getComputedStyle(el).backgroundColor };
      }),
    )
    .toEqual({ width: '2px', bg: 'rgb(20, 50, 94)', fill: 'rgba(0, 0, 0, 0)' });

  // The rail expands to show its labels.
  await page.getByRole('button', { name: 'Expand the menu' }).click();
  await expect(page.getByRole('button', { name: 'Collapse the menu' })).toHaveAttribute('aria-expanded', 'true');
  await expect(rail.getByText('Streams', { exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Collapse the menu' }).click();
});

test('the rail is as wide on every page', async ({ page }) => {
  await login(page, 'admin');
  const widths: number[] = [];
  for (const route of ['/#/overview', '/#/streams/demo', '/#/adapters', '/#/settings/access']) {
    await page.goto(route);
    await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
    await page.waitForTimeout(300);
    widths.push(await page.locator('aside.rail').evaluate((el) => el.getBoundingClientRect().width));
  }
  expect(new Set(widths).size, `rail widths ${widths.join(', ')}`).toBe(1);
  // Collapsed, the rail is 64px of icons; it is white with a hairline instead of a grey slab.
  expect(widths[0]).toBe(64);
  const look = await page.locator('aside.rail').evaluate((el) => {
    const cs = getComputedStyle(el);
    return { bg: cs.backgroundColor, border: cs.borderRightWidth };
  });
  expect(look).toEqual({ bg: 'rgb(255, 255, 255)', border: '1px' });
  // The page content starts to the right of the rail, with the same gutter as the header.
  for (const route of ['/#/settings/dvb', '/#/streams']) {
    await page.goto(route);
    const left = await page.locator('main h1, main h2').first().evaluate((el) => el.getBoundingClientRect().left);
    expect(left, route).toBeGreaterThanOrEqual(widths[0]);
  }
});

test('the user menu holds the password, Two-factor authentication and Sign out', async ({ page }) => {
  await login(page, 'admin');
  await page.locator('.userbox > button').click();
  await expect(page.getByRole('menuitem', { name: 'Change password' })).toBeVisible();
  await expect(page.getByRole('menuitem', { name: 'Sign out' })).toBeVisible();
  await expect(page.getByRole('menuitem', { name: 'Signed-in devices' })).toBeVisible();
  // This server supports two-factor authentication: /auth/me reports it.
  await expect(page.getByRole('menuitem', { name: 'Two-factor authentication' })).toBeVisible();
  // Two-factor authentication has its own dialog, not the password one.
  await page.getByRole('menuitem', { name: 'Two-factor authentication' }).click();
  await expect(page.getByRole('dialog', { name: 'Two-factor authentication' })).toBeVisible();
  await expect(page.getByRole('dialog', { name: 'Change my password' })).toHaveCount(0);
  await page.keyboard.press('Escape');

  // A server whose /auth/me has no two-factor field (an older gammity) shows no entry.
  await page.route('**/api/v1/auth/me', async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    for (const key of Object.keys(json.data)) if (/two_?factor|totp|mfa/i.test(key)) delete json.data[key];
    await route.fulfill({ response, json });
  });
  await page.reload();
  await page.locator('.userbox > button').click();
  await expect(page.getByRole('menuitem', { name: 'Change password' })).toBeVisible();
  await expect(page.getByRole('menuitem', { name: 'Two-factor authentication' })).toHaveCount(0);
});

test('old addresses redirect to where the page lives now', async () => {
  const { redirectLegacy, parseSettingsPath } = await import('../src/lib/nav');
  const moved: [string, string][] = [
    ['/cas', '/settings/dvb'],
    ['/cas/systems', '/settings/dvb'],
    ['/softcams', '/settings/dvb'],
    ['/users', '/settings/access'],
    ['/config', '/settings/backup/json'],
    ['/system', '/settings/system'],
    ['/transcoders/capabilities', '/settings/system'],
    ['/settings/logs', '/logs'],
    ['/settings/http', '/settings/network'],
    ['/settings/rtmp', '/settings/network'],
    ['/settings/logging', '/settings/system'],
    ['/settings/servers', '/settings/system'],
    ['/settings/users', '/settings/access'],
    ['/settings/tokens', '/settings/access'],
    ['/settings/auth', '/settings/access'],
    ['/settings/integrations', '/settings/epg'],
    ['/settings/cas', '/settings/dvb'],
    ['/settings/monitoring', '/settings/alerts'],
    ['/settings/events', '/settings/alerts'],
    ['/settings/versions', '/settings/backup/versions'],
    ['/settings/audit', '/settings/backup/audit'],
    ['/settings/json', '/settings/backup/json'],
    ['/settings/editor', '/settings/backup/json'],
  ];
  for (const [old, now] of moved) {
    expect(redirectLegacy(old), old).toBe(now);
    // What an old address redirects to is a real section, and is not redirected again.
    expect(redirectLegacy(now), `${now} is final`).toBeNull();
    if (now.startsWith('/settings/')) {
      const parsed = parseSettingsPath(now);
      expect(`/settings/${parsed.section}${parsed.sub ? `/${parsed.sub}` : ''}`, `${now} resolves`).toBe(now);
    }
  }
  // Current addresses are left alone.
  for (const path of ['/overview', '/streams', '/adapters', '/sessions/statistics', '/epg', '/logs', '/settings/network', '/settings/backup/audit']) {
    expect(redirectLegacy(path), path).toBeNull();
  }
  // An unknown section opens General; Backup & history without a sub-view lets the page pick the first one.
  expect(parseSettingsPath('/settings/nonsense').section).toBe('general');
  expect(parseSettingsPath('/settings/backup')).toEqual({ section: 'backup', sub: null });
  expect(parseSettingsPath('/settings/backup/audit')).toEqual({ section: 'backup', sub: 'audit' });
});

test('old addresses open the new place in the browser, with the query kept', async ({ page }) => {
  await login(page, 'admin');
  for (const [old, now] of [
    ['/#/users', /#\/settings\/access$/],
    ['/#/config', /#\/settings\/backup\/json$/],
    ['/#/softcams', /#\/settings\/dvb$/],
    ['/#/cas/systems', /#\/settings\/dvb$/],
    ['/#/settings/integrations', /#\/settings\/epg$/],
    ['/#/settings/monitoring', /#\/settings\/alerts$/],
    ['/#/settings/versions?rev=abc', /#\/settings\/backup\/versions\?rev=abc$/],
  ] as const) {
    await page.goto(old);
    await expect(page, old).toHaveURL(now);
  }
  await page.goto('/#/settings/dvb');
  await expect(settingsMenu(page).getByRole('link', { name: 'DVB & CAS' })).toHaveAttribute('aria-current', 'page');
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

test('an observer sees no editing controls', async ({ page }) => {
  await login(page, 'observer');
  await page.goto('/#/streams');
  await expect(page.getByRole('link', { name: 'Add stream' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Users', exact: true })).toHaveCount(0);
  // Users are for administrators: the Access view has the forms but not the user list.
  await page.goto('/#/settings/access');
  await expect(page.getByRole('heading', { name: 'Playback access' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Users', exact: true })).toHaveCount(0);
  // The pages of Backup & history that are for administrators do not show their tabs.
  await page.goto('/#/settings/backup');
  const backup = page.getByRole('navigation', { name: 'Backup and history sections' });
  await expect(backup.getByRole('link', { name: 'Raw config (JSON)' })).toBeVisible();
  for (const name of ['Versions', 'Audit log', 'Import']) await expect(backup.getByRole('link', { name })).toHaveCount(0);
  await page.goto('/#/multiplexes');
  await expect(page.getByRole('link', { name: 'New multiplex' })).toHaveCount(0);
  await page.goto('/#/streams');
  await page.goto('/#/streams/demo');
  // The stream page names the stream in its breadcrumb heading.
  await expect(page.getByRole('heading', { level: 1 })).toContainText(/Edited in the JSON editor|Renamed by the first|Demo channel|Two tabs/);
  await expect(page.getByRole('link', { name: 'Edit', exact: true })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Delete' })).toHaveCount(0);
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

  // The Nodes list has the server (a managed node) and says it is the one shown.
  await switcher.selectOption({ label: 'Nodes…' });
  await expect(page.getByRole('heading', { name: 'Nodes', level: 1 })).toBeVisible();
  const mirror = page.locator('li.nrow[data-node="mirror"]');
  await expect(mirror).toContainText('Reachable');
  await expect(mirror).toContainText('Shown now');
  await switcher.selectOption('');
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
    await switcher.selectOption({ label: 'Nodes…' });
    await expect(page.getByRole('heading', { name: 'Nodes', level: 1 })).toBeVisible();
    await expect(page.locator('li.nrow[data-node="mirror"]')).toContainText('Reachable');
    // Choosing the server asks for a token instead of showing it.
    await switcher.selectOption('mirror');
    await expect(page.getByLabel('API token', { exact: true })).toBeVisible();
  });
}

test('tab bars do not scroll vertically', async ({ page }) => {
  await login(page, 'admin');
  for (const route of ['/#/streams/demo', '/#/streams/demo/inputs', '/#/streams/demo/outputs', '/#/streams/+new', '/#/adapters', '/#/multiplexes', '/#/epg', '/#/settings/dvb', '/#/settings/backup']) {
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
  await page.goto('/#/streams/demo/settings');
  await expect(page.getByLabel('Name', { exact: true })).toBeVisible();
});
