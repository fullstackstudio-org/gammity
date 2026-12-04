// Settings > TLS (docs/tls.md): the certificate overview, an upload that is checked by the real
// server (the key belongs to the certificate, or a clear refusal), the reconnect dialog after a
// change of this page's own listener, keeping a waiting change from the new address, and the
// Let's Encrypt preparation. Installing on the test server's only listener would move it, so
// the install answer and the Let's Encrypt plan are stubbed; the checks themselves are real.
import { expect, test } from './test';
import { RUN_DIR } from './worker';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { login } from './helpers';

const here = dirname(fileURLToPath(import.meta.url));
const fixture = (name: string) => join(here, 'fixtures', 'tls', name);
const shots = join(RUN_DIR, 'shots');
const TOKEN = '0123456789abcdef0123456789abcdef';

test('TLS settings: overview, a checked upload, and a refused key of another certificate', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/tls');
  await expect(page.getByRole('heading', { name: 'HTTPS & certificates', level: 2 })).toBeVisible();
  const block = page.locator('[data-block="tls"]');
  await expect(block.getByRole('heading', { name: 'Certificates' })).toBeVisible();
  await expect(block).toContainText('No listener uses HTTPS yet');
  await expect(block).toContainText('Plain HTTP');
  // The expiry alert is set with the other alerts.
  await expect(block.getByRole('link', { name: 'Settings, Alerts' })).toHaveAttribute('href', '#/settings/alerts');

  // The key of another certificate: the server says why, Install stays off.
  await page.getByTestId('tls-files').setInputFiles([fixture('test-cert.pem'), fixture('other-key.pem')]);
  await expect(block.getByRole('list', { name: 'Chosen files' })).toContainText('other-key.pem');
  await block.getByRole('button', { name: 'Check files' }).click();
  const result = block.getByLabel('What the files hold');
  await expect(result).toContainText('does not belong to the certificate tv.example.com');
  await expect(block.getByRole('button', { name: /^Install on/ })).toBeDisabled();

  // The right key: recognised, sorted, usable.
  await block.getByRole('button', { name: 'Remove other-key.pem' }).click();
  await page.getByTestId('tls-files').setInputFiles([fixture('test-key.pem')]);
  await block.getByRole('button', { name: 'Check files' }).click();
  await expect(result).toContainText('Server certificate');
  await expect(result).toContainText('Private key');
  await expect(result).toContainText('For tv.example.com');
  await expect(result).toHaveAttribute('data-usable', 'true');
  await expect(block.getByRole('button', { name: /^Install on/ })).toBeEnabled();
  await page.screenshot({ path: join(shots, 'tls-settings.png'), fullPage: true });
});

test('TLS settings: installing on this page\'s listener asks to reconnect on the new address', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/tls');
  const block = page.locator('[data-block="tls"]');
  // The server would move this page's listener to HTTPS; its answer carries listener_change.
  await page.route('**/api/v1/tls/upload', (route) =>
    route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        ok: true,
        revision: 'abcdef0123456789',
        data: { analysis: { items: [], chain: [], errors: [], warnings: [] } },
        listener_change: {
          token: TOKEN,
          expires_in_ms: 60_000,
          expires_at_ms: Date.now() + 60_000,
          from: '127.0.0.1:18080',
          confirmable_here: false,
          listeners: [{ bind: '0.0.0.0:18443', tls: true, ui: true, api: true }],
        },
      }),
    }),
  );
  await page.getByTestId('tls-files').setInputFiles([fixture('test-cert.pem'), fixture('test-key.pem')]);
  await block.getByRole('button', { name: 'Check files' }).click();
  await expect(block.getByLabel('What the files hold')).toHaveAttribute('data-usable', 'true');
  await block.getByRole('button', { name: /^Install on/ }).click();

  const dialog = page.getByRole('dialog', { name: 'Reconnect on the new address' });
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('127.0.0.1:18080');
  await expect(dialog.locator('[data-countdown]')).toHaveText(/^(60|59|58) s$/);
  await page.waitForTimeout(400);
  const link = dialog.getByRole('link', { name: /Open https:\/\/127\.0\.0\.1:18443/ });
  await expect(link).toHaveAttribute('href', `https://127.0.0.1:18443/#/settings/tls?listener_confirm=${TOKEN}`);
  await page.screenshot({ path: join(shots, 'tls-reconnect-dialog.png') });
  await dialog.getByRole('button', { name: 'Close', exact: true }).last().click();
  await expect(dialog).toBeHidden();
});

test('TLS settings: a waiting change is kept from the new address', async ({ page }) => {
  await page.route('**/api/v1/config/listeners/pending', (route) =>
    route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        ok: true,
        revision: 'abcdef0123456789',
        data: {
          pending: {
            token: TOKEN,
            expires_in_ms: 45_000,
            expires_at_ms: Date.now() + 45_000,
            from: '127.0.0.1:18079',
            confirmable_here: true,
            listeners: [{ bind: '127.0.0.1:18080', tls: false, ui: true, api: true }],
          },
        },
      }),
    }),
  );
  let confirmed: unknown = null;
  await page.route('**/api/v1/config/listeners/confirm', async (route) => {
    confirmed = route.request().postDataJSON();
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ ok: true, revision: 'abcdef0123456789', data: { confirmed: true } }),
    });
  });
  await login(page, 'admin');
  const dialog = page.getByRole('dialog', { name: 'Keep the new listener?' });
  await expect(dialog).toBeVisible();
  // Past the opening animation.
  await page.waitForTimeout(400);
  await page.screenshot({ path: join(shots, 'tls-keep-dialog.png') });
  await dialog.getByRole('button', { name: 'Keep the change' }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText('Listener change kept')).toBeVisible();
  expect(confirmed).toEqual({ token: TOKEN });
});

test("TLS settings: Let's Encrypt gets a certificate with one button and shows its status", async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/tls');
  const block = page.locator('[data-block="acme"]');
  let sent: Record<string, unknown> | null = null;
  let polls = 0;
  const cert = {
    cert: '/etc/gammity/data/acme/tv.example.com/fullchain.pem',
    listeners: ['0.0.0.0:443'],
    domains: ['tv.example.com'],
    email: 'ops@example.com',
    staging: false,
    directory: 'https://acme-v02.api.letsencrypt.org/directory',
    skip_dns_check: false,
    names: [] as string[],
    auto_renew: true,
    failures: 0,
  };
  await page.route('**/api/v1/tls/acme', async (route) => {
    if (route.request().method() === 'POST') {
      sent = route.request().postDataJSON();
      await route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({ ok: true, revision: 'abcdef0123456789', data: { listener: '0.0.0.0:443', domains: ['tv.example.com'], created_listener: true, dns: [] } }),
      });
      return;
    }
    polls += 1;
    const now = Date.now();
    const certificates = !sent
      ? []
      : polls < 3
        ? [{ ...cert, state: 'pending', phase: 'validating', next_attempt_ms: now }]
        : [{ ...cert, state: 'valid', names: ['tv.example.com'], issuer: 'CN=R11, O=Let\'s Encrypt, C=US', not_after_ms: now + 89 * 864e5, days_left: 89, next_attempt_ms: now + 59 * 864e5, last_success_ms: now }];
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ ok: true, revision: 'abcdef0123456789', data: { certificates, challenge_listener: sent ? '0.0.0.0:80' : null } }),
    });
  });
  await block.getByLabel('Domain names').fill('TV.example.com');
  await block.getByLabel('E-mail for the account').fill('ops@example.com');
  await block.getByRole('button', { name: 'Get certificate' }).click();
  const status = block.locator('[data-acme-cert="tv.example.com"]');
  await expect(status.locator('[data-acme-state="valid"]')).toBeVisible({ timeout: 15_000 });
  await expect(status).toContainText('Auto-renew');
  await expect(status.getByRole('button', { name: 'Renew now' })).toBeVisible();
  expect(sent).toMatchObject({ domains: ['tv.example.com'], email: 'ops@example.com', staging: false, skip_dns_check: false, create_http_listener: true });
  await page.screenshot({ path: join(shots, 'tls-acme.png'), fullPage: true });
});

test("TLS settings: certbot (More options) shows the checks and the command to run as root", async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/tls');
  await page.locator('[data-block="acme"]').getByRole('button', { name: 'More options' }).click();
  await page.getByRole('switch', { name: 'Use certbot instead' }).click();
  const block = page.locator('[data-block="certbot"]');
  let sent: Record<string, unknown> | null = null;
  await page.route('**/api/v1/tls/letsencrypt', async (route) => {
    sent = route.request().postDataJSON();
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        ok: true,
        revision: 'abcdef0123456789',
        data: {
          domains: ['tv.example.com'],
          dns: [{ domain: 'tv.example.com', addresses: ['192.0.2.10'], local: ['192.0.2.10'], verdict: 'points at this host (192.0.2.10)', ok: true }],
          certbot: null,
          install_hint: 'certbot is not installed: install it with `apt install certbot` (Debian, Ubuntu)',
          challenge: { method: 'webroot', webroot: '/etc/gammity/data/acme-webroot' },
          created_listener: true,
          command: 'sudo /usr/local/bin/gammity tls letsencrypt -c /etc/gammity/gammity.json --domain tv.example.com --email ops@example.com',
          why_root: 'certbot needs root.',
        },
      }),
    });
  });
  await block.getByLabel('Domain names').fill('TV.example.com');
  await block.getByLabel('E-mail for the account').fill('ops@example.com');
  await block.getByRole('button', { name: 'Check and prepare' }).click();
  const plan = block.getByLabel("Let's Encrypt preparation");
  await expect(plan).toContainText('points at this host');
  await expect(plan).toContainText('apt install certbot');
  await expect(plan).toContainText('the challenge listener was added');
  await expect(plan.getByRole('textbox', { name: "Command for Let's Encrypt" }).or(plan.getByText('sudo /usr/local/bin/gammity tls letsencrypt'))).toBeVisible();
  expect(sent).toMatchObject({ domains: ['tv.example.com'], email: 'ops@example.com', staging: false });
  await page.screenshot({ path: join(shots, 'tls-letsencrypt.png'), fullPage: true });
});
