// "Keep me signed in": a login with the checkbox survives a reload after a restart of the server,
// and the user menu lists the signed-in devices, each of which can be signed out. This spec starts
// its own `gammity run` (on GAMMITY_E2E_PORT + 1) so it can stop and start it again; the shared
// server of the other specs keeps running.
import { expect, test, type Page } from '@playwright/test';
import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { PASSWORD } from './helpers';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const bin = join(root, 'target', 'debug', 'gammity');
const dir = join(here, '.run', 'remember');
const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080) + 1;
const base = `http://127.0.0.1:${port}`;

let child: ChildProcess | null = null;

async function start() {
  child = spawn(bin, ['run', '-c', join(dir, 'config.json')], { cwd: root, stdio: 'ignore' });
  const deadline = Date.now() + 30_000;
  for (;;) {
    try {
      const r = await fetch(`${base}/api/v1/health`);
      if (r.ok) return;
    } catch {
      // Not up yet.
    }
    if (Date.now() > deadline) throw new Error('the second gammity did not start');
    await new Promise((r) => setTimeout(r, 200));
  }
}

async function stop() {
  const c = child;
  child = null;
  if (!c || c.exitCode !== null) return;
  const exited = new Promise((r) => c.once('exit', r));
  c.kill('SIGTERM');
  await exited;
}

test.beforeAll(async () => {
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  const hashed = spawnSync(bin, ['hash-password'], { input: `${PASSWORD}\n`, encoding: 'utf8' });
  const hash = hashed.stdout.trim().split('\n').pop();
  const config = {
    version: 1,
    http: { listeners: [{ bind: `127.0.0.1:${port}` }] },
    users: [{ name: 'admin', password_hash: hash, role: 'admin' }],
    streams: [],
  };
  writeFileSync(join(dir, 'config.json'), `${JSON.stringify(config, null, 2)}\n`);
  await start();
});

test.afterAll(async () => {
  await stop();
  rmSync(dir, { recursive: true, force: true });
});

async function signIn(page: Page, remember: boolean) {
  await page.goto(`${base}/`);
  await page.getByLabel('User name').fill('admin');
  await page.getByLabel('Password').fill(PASSWORD);
  const box = page.getByLabel('Keep me signed in');
  await expect(box).toBeVisible();
  if (remember) await box.check();
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

test('a remembered login survives a restart of the server; devices can be signed out', async ({ browser }) => {
  const kept = await browser.newContext();
  const page = await kept.newPage();
  await signIn(page, true);
  const forgotten = await browser.newContext();
  const other = await forgotten.newPage();
  await signIn(other, false);

  await stop();
  await start();

  // The server forgot every session: only the remembered browser comes back in.
  await page.reload();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
  await other.reload();
  await expect(other.getByRole('button', { name: 'Sign in' })).toBeVisible();

  // A second remembered browser, then the list in the user menu.
  const second = await browser.newContext();
  const secondPage = await second.newPage();
  await signIn(secondPage, true);

  await page.getByRole('button', { name: 'admin', exact: true }).click();
  await page.getByRole('menuitem', { name: 'Signed-in devices' }).click();
  const dialog = page.getByRole('dialog', { name: 'Signed-in devices' });
  const rows = dialog.getByRole('list', { name: 'Signed-in devices' }).getByRole('listitem');
  await expect(rows).toHaveCount(2);
  await expect(rows.filter({ hasText: 'This browser' })).toHaveCount(1);

  // Sign out the other browser: it lands on the sign-in page at its next visit.
  await rows.filter({ hasNotText: 'This browser' }).getByRole('button', { name: 'Sign out' }).click();
  await expect(rows).toHaveCount(1);
  await secondPage.reload();
  await expect(secondPage.getByRole('button', { name: 'Sign in' })).toBeVisible();

  // Sign out everywhere ends this browser too.
  await dialog.getByRole('button', { name: 'Sign out everywhere' }).click();
  await dialog.getByRole('button', { name: 'Yes' }).click();
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible();
  await page.reload();
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible();

  await kept.close();
  await forgotten.close();
  await second.close();
});
