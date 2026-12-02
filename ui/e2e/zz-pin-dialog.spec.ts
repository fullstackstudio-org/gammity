// "Pin all defaults" on a config with EPG sources of every type and a long list of streams: the
// pinned config is valid (EIT-only settings stay off XMLTV sources and the other way round), the
// review dialog lays out as one column whose diff is the only thing that scrolls, and a pin that
// would not validate is refused. Runs after zz-defaults and puts the e2e config back at the end: it writes EPG sources and streams.
import { expect, test } from '@playwright/test';
import { readFileSync, writeFileSync } from 'node:fs';
import { CONFIG, configInFile, login, PASSWORD } from './helpers';

let original = '';
const SHOT = process.env.GAMMITY_E2E_SHOTS ?? 'e2e/.run/results';

const revision = (page: import('@playwright/test').Page) =>
  page.evaluate(async () => (await (await fetch('/api/v1/config')).json()).data.status.revision as string);

test.describe.configure({ mode: 'serial' });

async function prepare(page: import('@playwright/test').Page) {
  original = readFileSync(CONFIG, 'utf8');
  const config = JSON.parse(original);
  const before = await revision(page);
  config.epg = {
    sources: [
      { id: 'guide-url', url: 'https://example.com/guide.xml' },
      { id: 'guide-file', type: 'xmltv', path: '/var/lib/gammity/guide.xml' },
      { id: 'eit-stream', type: 'eit', stream: 'demo' },
    ],
  };
  // Many streams: the diff of the pin is long.
  for (let i = 0; i < 25; i++) {
    config.streams.push({
      id: `pinlong-${i}`,
      name: `Pin test ${i}`,
      inputs: [{ type: 'file', id: 'main', path: config.streams[0].inputs[0].path }],
      outputs: [{ type: 'http_ts', id: 'ts' }],
    });
  }
  writeFileSync(CONFIG, `${JSON.stringify(config, null, 2)}\n`);
  await expect.poll(() => revision(page), { timeout: 20_000 }).not.toBe(before);
}

test('a pin that would not validate is refused: the dialog lists why and stays closed to saving', async ({ page, playwright }) => {
  await login(page, 'admin');
  await prepare(page);
  // Another session of its own: logging in again on the page's would end the page's session.
  const api = await playwright.request.newContext({ baseURL: `http://127.0.0.1:${Number(process.env.GAMMITY_E2E_PORT ?? 18080)}` });
  // The server refuses the wrong pin of the old versions (EIT-only settings on XMLTV sources).
  const signin = await api.post('/api/v1/auth/login', { data: { user: 'admin', password: PASSWORD } });
  const csrf = ((await signin.json()) as { data: { csrf_token: string } }).data.csrf_token;
  const view = ((await (await api.get('/api/v1/config')).json()) as { data: { config: any; status: { revision: string } } }).data;
  view.config.epg.sources[0].days = 7;
  view.config.epg.sources[0].schedule = true;
  const res = await api.put('/api/v1/config', { data: view.config, headers: { 'X-CSRF-Token': csrf, 'If-Match': view.status.revision } });
  const bad = { status: res.status(), body: await res.text() };
  await api.dispose();
  expect(bad.status).toBe(422);
  expect(bad.body).toContain('only valid for sources of type');
  expect(configInFile().epg.sources[0].days).toBeUndefined();

  // The same mistake in the change under review: the plan of the server names every problem.
  await page.route('**/api/v1/config/plan', async (route) => {
    const body = JSON.parse(route.request().postData() ?? '{}');
    for (const i of [0, 1]) Object.assign(body.epg.sources[i], { days: 7, schedule: true, tables: 'both' });
    await route.fulfill({ response: await route.fetch({ postData: JSON.stringify(body) }) });
  });
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto('/#/system');
  await page.getByTestId('pin-defaults').getByRole('button', { name: 'Pin all defaults' }).click();
  const dialog = page.getByRole('dialog');
  const problems = dialog.getByRole('alert').filter({ hasText: /problems/ });
  await expect(problems).toContainText('6 problems');
  await expect(problems).toContainText('cannot be saved');
  // Six problems fold away behind their count; the list opens on request.
  await expect(problems.getByRole('listitem')).toHaveCount(0);
  await problems.getByRole('button', { name: 'Show the list' }).click();
  await expect(problems.getByRole('listitem')).toHaveCount(6);
  await expect(dialog.getByRole('button', { name: /^Pin defaults/ })).toBeDisabled();
  await page.screenshot({ path: `${SHOT}/pin-dialog-problems.png` });
  await dialog.getByRole('button', { name: 'Back to editing' }).click();
  await page.unroute('**/api/v1/config/plan');
});

test('Pin all defaults keeps a config with every EPG source type valid and lays out as one scroll', async ({ page }) => {
  await login(page, 'admin');
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto('/#/system');
  const card = page.getByTestId('pin-defaults');
  await card.getByRole('button', { name: 'Pin all defaults' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toContainText(/Writes \d+ defaults into settings that are empty now/);
  await expect(dialog.getByRole('group', { name: 'Changes' })).toBeVisible();
  // Valid: no problems, the button is on.
  await expect(dialog.getByRole('alert').filter({ hasText: /problem/ })).toHaveCount(0);
  // The plan is the server's: the button names what saving does to the channels.
  const confirm = dialog.getByRole('button', { name: /^Pin defaults/ });
  await expect(confirm).toBeEnabled();

  // One column: the dialog fits the window, the footer is on screen, and only the diff scrolls.
  const layout = await dialog.evaluate((el) => {
    const rect = (s: string) => el.querySelector(s)?.getBoundingClientRect();
    const scrolls = (s: string) => {
      const n = el.querySelector(s) as HTMLElement | null;
      return n ? n.scrollHeight > n.clientHeight + 1 && getComputedStyle(n).overflowY !== 'visible' : null;
    };
    return {
      dialogBottom: el.getBoundingClientRect().bottom,
      footerBottom: rect('footer')?.bottom,
      diffScrolls: scrolls('[data-review-diff]'),
      bodyScrolls: scrolls('.body'),
      preScrolls: scrolls('[data-review-diff] pre'),
      diffHeight: rect('[data-review-diff]')?.height,
      viewport: window.innerHeight,
    };
  });
  expect(layout.footerBottom).toBeLessThanOrEqual(layout.viewport);
  expect(layout.dialogBottom).toBeLessThanOrEqual(layout.viewport);
  expect(layout.diffScrolls).toBe(true);
  expect(layout.bodyScrolls).toBe(false);
  expect(layout.preScrolls).toBe(false);
  expect(layout.diffHeight).toBeGreaterThan(300);
  await page.screenshot({ path: `${SHOT}/pin-dialog-long.png` });
  // A short window: nothing is cut off, the footer stays on screen.
  await page.setViewportSize({ width: 1280, height: 480 });
  const short = await dialog.evaluate((el) => ({ footer: el.querySelector('footer')?.getBoundingClientRect().bottom ?? 0, h: window.innerHeight }));
  expect(short.footer).toBeLessThanOrEqual(short.h);
  await page.setViewportSize({ width: 1280, height: 800 });

  await confirm.click();
  await expect(page.getByText(/^Pinned \d+ defaults/)).toBeVisible();
  const saved = configInFile();
  const [url, file, eit] = saved.epg.sources;
  for (const x of [url, file]) {
    expect(x.refresh_s).toBe(21600);
    expect(x.schedule).toBeUndefined();
    expect(x.days).toBeUndefined();
    expect(x.tables).toBeUndefined();
  }
  expect(eit.schedule).toBe(true);
  expect(eit.days).toBe(7);
  expect(eit.tables).toBe('both');
  expect(eit.refresh_s).toBeUndefined();
  // Pin all also writes the update setting (it used to be skipped: the section is absent).
  expect(saved.settings.update.api).toBe(true);
});

test('the e2e config is put back', async ({ page }) => {
  await login(page, 'admin');
  const before = await revision(page);
  writeFileSync(CONFIG, original);
  await expect.poll(() => revision(page), { timeout: 20_000 }).not.toBe(before);
});
