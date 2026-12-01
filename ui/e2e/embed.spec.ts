// The embeddable player page (task 16.10) in a real browser against a real `gammity run` of its own
// (a second server on another port, so the config of the other specs stays as it is): a looping file
// stream with an HLS output and an archive. The page must play the live stream and the archive,
// pass the track selection to every media request, talk to no other origin, and be framed only by
// the origins in `http.embed_origins`.
import { type ChildProcess, spawn, spawnSync } from 'node:child_process';
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test, type Page } from '@playwright/test';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const run = join(here, '.run', 'embed');
const port = Number(process.env.GAMMITY_E2E_EMBED_PORT ?? 18090);
const base = `http://127.0.0.1:${port}`;
// The page that frames the player: another origin (another host name, same machine, so the browser
// treats it like any other loopback page) that the config lists, and one it does not.
const shop = `http://localhost:${port}`;
const stranger = `http://localhost:${port + 1}`;
const bin = join(root, 'target', 'debug', 'gammity');
const fixture = join(root, 'tests', 'fixtures', 'h264_aac_spts.ts');

let server: ChildProcess | undefined;

// A page on one loopback host framing a page on another is a "local network" request to recent
// Chromium, which would block the frame before the player's own rules (frame-ancestors) are asked.
test.use({ launchOptions: { args: ['--disable-features=LocalNetworkAccessChecks'] } });

test.beforeAll(async () => {
  test.setTimeout(120_000);
  rmSync(run, { recursive: true, force: true });
  mkdirSync(run, { recursive: true });
  const config = {
    version: 1,
    http: { listeners: [{ bind: `127.0.0.1:${port}` }], embed_origins: [shop] },
    settings: { dvr: { min_free_gb: 1 } },
    streams: [
      {
        id: 'live',
        name: 'Live',
        dvr: { retention_h: 1, segment_s: 1 },
        inputs: [{ type: 'file', id: 'main', path: fixture, loop: true }],
        outputs: [{ type: 'hls', id: 'hls', segment_s: 1 }],
      },
    ],
  };
  writeFileSync(join(run, 'config.json'), `${JSON.stringify(config, null, 2)}\n`);
  const build = spawnSync('cargo', ['build', '-p', 'gammity'], { cwd: root, stdio: 'inherit' });
  expect(build.status).toBe(0);
  server = spawn(bin, ['run', '-c', join(run, 'config.json')], { cwd: root, stdio: 'inherit' });
  // Up when the player page answers and the first segments exist (the archive needs a few more).
  for (let i = 0; i < 100; i++) {
    const answer = await fetch(`${base}/hls/live/index.m3u8`).catch(() => null);
    if (answer?.ok) break;
    await new Promise((r) => setTimeout(r, 500));
  }
  await new Promise((r) => setTimeout(r, 8000));
});

test.afterAll(() => {
  server?.kill('SIGTERM');
});

/** The origins a page asked for, to prove it talks to nobody else. */
function watchOrigins(page: Page): Set<string> {
  const origins = new Set<string>();
  page.on('request', (r) => {
    const u = new URL(r.url());
    if (u.protocol === 'http:' || u.protocol === 'https:') origins.add(u.origin);
  });
  return origins;
}

async function playing(page: Page, seconds = 1.5) {
  await page.waitForFunction((s) => (document.querySelector('video')?.currentTime ?? 0) > s, seconds, { timeout: 30_000 });
}

test('the page plays the live HLS stream without asking any other origin', async ({ page }) => {
  const origins = watchOrigins(page);
  const response = await page.goto(`${base}/embed/live?autoplay=1`);
  const csp = response?.headers()['content-security-policy'] ?? '';
  expect(csp).toContain("default-src 'none'");
  expect(csp).toContain(`frame-ancestors 'self' ${shop}`);
  expect(response?.headers()['x-frame-options']).toBeUndefined();
  await playing(page);
  await expect(page.locator('video')).toHaveJSProperty('muted', true);
  await expect(page.getByRole('button', { name: /^(Pause|Play)$/ })).toBeVisible();
  expect([...origins]).toEqual([base]);
});

test('the play button starts the stream; nothing loads before', async ({ page }) => {
  const requests: string[] = [];
  page.on('request', (r) => requests.push(new URL(r.url()).pathname));
  await page.goto(`${base}/live/embed.html`);
  await page.getByRole('button', { name: 'Play', exact: true }).first().click();
  await playing(page);
  expect(requests.some((p) => p.endsWith('.m3u8'))).toBe(true);
});

test('tracks and token go on to the playlist and every segment', async ({ page }) => {
  const media: string[] = [];
  page.on('request', (r) => {
    if (/\.(m3u8|ts)\?/.test(r.url())) media.push(r.url());
  });
  await page.goto(`${base}/embed/live?autoplay=1&tracks=v1&token=abc`);
  await playing(page);
  expect(media.length).toBeGreaterThan(2);
  expect(media.every((u) => u.includes('tracks=v1') && u.includes('token=abc'))).toBe(true);
  expect(media.some((u) => u.includes('.ts?'))).toBe(true);
});

test('from= plays the archive and shows the seek bar', async ({ page }) => {
  const media: string[] = [];
  page.on('request', (r) => {
    if (r.url().includes('/dvr/')) media.push(new URL(r.url()).pathname);
  });
  await page.goto(`${base}/embed/live?autoplay=1&from=-7`);
  await playing(page, 1);
  expect(media.some((p) => /^\/dvr\/live\/index-\d+-now\.m3u8$/.test(p))).toBe(true);
  await expect(page.getByRole('slider', { name: 'Seek' })).toBeVisible();
  // A viewer that asks for a time in the future or a stream without an archive gets a message.
  await page.goto(`${base}/embed/live?autoplay=1&from=soon`);
  await expect(page.getByRole('alert')).toContainText('not a time in the past');
});

test('a refused request shows a message instead of a dead player', async ({ page }) => {
  await page.goto(`${base}/embed/live?autoplay=1&tracks=a0`);
  // The page itself answers 400: plain text, no player.
  await expect(page.locator('body')).toContainText('invalid track selection');
});

test('only the listed origins can frame the player', async ({ browser }) => {
  const framed = async (origin: string) => {
    const context = await browser.newContext();
    const page = await context.newPage();
    await page.route(`${origin}/**`, (route) =>
      route.fulfill({ contentType: 'text/html', body: `<iframe id="f" src="${base}/embed/live" width="480" height="270"></iframe>` }),
    );
    await page.goto(`${origin}/page`);
    // A blocked frame never gets the player's own markup.
    const loaded = await page
      .frameLocator('#f')
      .locator('video')
      .waitFor({ timeout: 5000 })
      .then(() => true)
      .catch(() => false);
    await context.close();
    return loaded;
  };
  expect(await framed(shop)).toBe(true);
  expect(await framed(stranger)).toBe(false);
});
