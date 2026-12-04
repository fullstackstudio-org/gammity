// DRM in the dashboard (task 16.15): key providers in Settings > DRM (a static one and a BuyDRM
// key server) with their state and the Test button, secrets that stay `***`, and the `drm` block
// of a DASH and an HLS output with its checks. The server is real. No real key server is
// involved: the static provider answers from its own keys, and the key server is a closed port on
// loopback, so its test must fail with a message (the fake key servers of the Rust tests speak
// HTTPS with a test CA, which the dashboard cannot start). The providers are removed again at the
// end, so the specs after this one start from the same config.
import { expect, test } from '@playwright/test';
import { configInFile, login, reviewAndSave, streamsInFile } from './helpers';
import { pick } from './pick';

// Test values only: a key id and key from the docs of the common encryption examples.
const KEY_ID = '00112233445566778899aabbccddeeff';
const KEY = '0f0e0d0c0b0a09080706050403020100';
const PSSH = 'CAESEAEjRWeJq83vASNFZ4mrze8=';

const providers = () => (configInFile().drm?.providers ?? []) as Record<string, unknown>[];

test('DRM settings: a static provider is saved and tested, a BuyDRM key server keeps its token and fails its test', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page, 'admin');
  await page.goto('/#/settings/drm');
  await expect(page.getByRole('heading', { name: 'DRM', level: 2 })).toBeVisible();
  await expect(page.getByRole('region', { name: 'Key providers', exact: true })).toBeVisible();

  const list = page.getByRole('region', { name: 'Key providers', exact: true });
  // A static provider: the type is picked before it is added; its keys and the Widevine pssh data.
  await pick(page, list.getByRole('combobox', { name: 'Type of the new key provider' }), /^Static keys/);
  await list.getByRole('button', { name: 'Add key provider' }).click();
  const statik = page.getByRole('region', { name: 'key provider 1' });
  await statik.getByLabel(/^ID/).fill('e2e-keys');
  await statik.getByRole('button', { name: /^Add key/ }).click();
  await statik.getByLabel(/^Key ID/).fill(KEY_ID);
  await statik.locator('input[type="password"]').first().fill(KEY);
  await statik.getByLabel(/^Widevine/).fill(PSSH);

  // A key server: the BuyDRM preset comes first, its url is the preset's own.
  await pick(page, list.getByRole('combobox', { name: 'Type of the new key provider' }), /^Key server/);
  await list.getByRole('button', { name: 'Add key provider' }).click();
  const server = page.getByRole('region', { name: 'key provider 2' });
  await expect(server.getByLabel(/^ID/)).toHaveValue(/^buydrm/);
  await expect(server.getByRole('radiogroup', { name: /^Preset/ }).getByRole('radio', { name: /^BuyDRM/ })).toBeChecked();
  await server.getByLabel(/^ID/).fill('e2e-kms');
  // A closed port on loopback: the request fails at once (https is required).
  await server.getByLabel(/^URL/).fill('https://127.0.0.1:9/cpix');
  await server.locator('input[type="password"]').first().fill('e2e-token-value');
  // Timeouts, the stale limit and the rest are under "More options".
  await expect(server.getByLabel(/^Timeout/)).toBeHidden();
  await server.getByText('More options').first().click();
  await server.getByLabel(/^Timeout/).fill('2');
  await server.getByLabel(/^Retries/).fill('0');
  await expect(server.getByLabel(/^Keep an old key for/)).toBeVisible();

  // Save & test: the saved providers are tested one after the other.
  await page.getByRole('button', { name: 'Save & test' }).click();
  await page.getByRole('dialog').getByRole('button', { name: /^Save/ }).click();
  const results = page.getByRole('region', { name: 'Test results' });
  await expect(results).toContainText('Key provider e2e-keys: test passed', { timeout: 30_000 });
  await expect(results).toContainText('Key provider e2e-kms: test failed', { timeout: 30_000 });

  expect(providers().map((p) => p.id)).toEqual(['e2e-keys', 'e2e-kms']);
  expect(providers()[1]).toMatchObject({ type: 'cpix', preset: 'buydrm', token: 'e2e-token-value' });

  // The overview above the form: both providers, with their type, and the Test button of each.
  const table = page.getByRole('table', { name: 'Key providers, live' });
  await expect(table).toBeVisible();
  const keys = table.locator('tr[data-provider="e2e-keys"]');
  const kms = table.locator('tr[data-provider="e2e-kms"]');
  await expect(keys).toContainText('Static keys');
  await expect(kms).toContainText('BuyDRM');
  await keys.getByRole('button', { name: 'Test' }).click();
  const passed = table.locator('tr.result').first();
  await expect(passed).toContainText('e2e-keys: test passed');
  await expect(passed).toContainText('Systems back');
  await kms.getByRole('button', { name: 'Test' }).click();
  await expect(table).toContainText('e2e-kms: test failed');
  // Nothing uses the key server yet: its state stays "Not asked yet" (the next spec puts an output on it).
  await expect(kms).toContainText('Not asked yet');

  // Secrets stay out of the API and the form, and survive another save.
  const shown = await page.evaluate(async () => (await (await fetch('/api/v1/config')).json()).data.config.drm.providers.map((p: Record<string, unknown>) => p.token ?? p.keys));
  expect(JSON.stringify(shown)).not.toContain('e2e-token-value');
  expect(JSON.stringify(shown)).not.toContain(KEY);
  await page.reload();
  const again = page.getByRole('region', { name: 'key provider 2' });
  await expect(again.getByText('Stored').first()).toBeVisible();
  // Settings that hold a value are open already.
  await expect(again.getByLabel(/^Timeout/)).toBeVisible();
  await again.getByLabel(/^Timeout/).fill('3');
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => providers()[1]?.timeout_s).toBe(3);
  expect(providers()[1]).toMatchObject({ token: 'e2e-token-value' });
  expect(providers()[0]).toMatchObject({ id: 'e2e-keys', type: 'static' });
});

test('the DRM block of a DASH and an HLS output offers the systems of the provider and says what is wrong', async ({ page }) => {
  test.setTimeout(90_000);
  await login(page, 'admin');
  await page.goto('/#/streams/demo/outputs');
  await page.getByRole('button', { name: 'Add output' }).click();
  await page.getByRole('dialog', { name: 'Add output' }).getByRole('radio', { name: /^DASH/ }).click();
  const drawer = page.getByRole('dialog').last();
  await expect(drawer).toContainText('DASH output');

  const block = drawer.locator('[data-block="output-drm"]');
  await expect(block).toContainText('Common encryption');
  await block.getByLabel('Encrypt with DRM').check();
  // The first provider is picked: the static one gives ClearKey and the Widevine it has pssh data for.
  const provider = block.getByLabel('Key provider');
  await expect(provider).toHaveValue('e2e-keys');
  await expect(block.getByRole('checkbox', { name: 'ClearKey' })).toBeChecked();
  await expect(block.getByRole('checkbox', { name: 'Widevine' })).toBeVisible();
  await expect(block.getByRole('checkbox', { name: 'PlayReady' })).toHaveCount(0);
  await expect(block.getByRole('checkbox', { name: 'FairPlay' })).toHaveCount(0);

  // The key server gives Widevine, PlayReady and FairPlay, and no ClearKey; the systems follow.
  await provider.selectOption('e2e-kms');
  await expect(block.getByRole('checkbox', { name: 'ClearKey' })).toHaveCount(0);
  await expect(block.getByRole('checkbox', { name: 'Widevine' })).toBeChecked();
  await expect(block.getByRole('checkbox', { name: 'PlayReady' })).toBeChecked();
  const fairplay = block.getByRole('checkbox', { name: 'FairPlay' });
  await expect(fairplay).not.toBeChecked();

  // FairPlay needs cbcs: said at once, gone when the scheme is cbcs.
  await fairplay.check();
  await expect(block).toContainText('FairPlay needs the cbcs scheme.');
  await block.getByRole('group', { name: 'Scheme' }).getByRole('button', { name: /cbcs/i }).click();
  await expect(block).not.toContainText('FairPlay needs the cbcs scheme.');

  // Rotation with a key server needs nothing more; a static provider with one key cannot rotate.
  await provider.selectOption('e2e-keys');
  await block.getByLabel(/^Key rotation/).fill('60');
  await expect(block).toContainText('cannot rotate');
  await block.getByLabel(/^Key rotation/).fill('0');
  await expect(block).not.toContainText('cannot rotate');
  // The output keeps the key server, with Widevine (cbcs), and is saved at the end.
  await provider.selectOption('e2e-kms');
  await expect(block.getByRole('checkbox', { name: 'Widevine' })).toBeChecked();
  await drawer.getByRole('button', { name: 'Done' }).click();

  // HLS: DRM needs fMP4 segments.
  await page.getByRole('button', { name: 'Add output' }).click();
  await page.getByRole('dialog', { name: 'Add output' }).getByRole('radio', { name: /^HLS/ }).click();
  const hls = page.getByRole('dialog').last();
  await expect(hls).toContainText('HLS output');
  const hlsBlock = hls.locator('[data-block="output-drm"]');
  await hlsBlock.getByLabel('Encrypt with DRM').check();
  await expect(hlsBlock).toContainText('DRM needs fMP4 segments');
  await hls.getByRole('group', { name: /^Container/ }).getByRole('button', { name: 'Fragmented MP4' }).click();
  await expect(hlsBlock).not.toContainText('DRM needs fMP4 segments');
  // The HLS output was only a check: it goes again, the DASH output is saved.
  await hls.getByRole('button', { name: 'Remove output' }).click();
  await page.locator('[data-confirm-action]').click();
  await reviewAndSave(page);
  await expect.poll(() => (streamsInFile().find((x) => x.id === 'demo')?.outputs ?? []).map((o) => o.type)).toEqual(['http_ts', 'dash']);
  expect((streamsInFile().find((x) => x.id === 'demo')?.outputs?.[1] as unknown as { drm: Record<string, unknown> }).drm).toMatchObject({ provider: 'e2e-kms', scheme: 'cbcs', systems: ['widevine'] });
});

test('an output without a key shows "No DRM key (fail closed)" with the reason, and the provider shows its error', async ({ page }) => {
  test.setTimeout(90_000);
  await login(page, 'admin');
  // The real server: the key server is a closed port, so the output gets no key and fails closed.
  await page.goto('/#/streams/demo/outputs');
  // Output ids are numbered and not shown: the row is the DASH one.
  const row = page.getByRole('button', { name: /^Edit output/ }).filter({ hasText: 'DASH' });
  await expect(row).toContainText('No DRM key (fail closed)', { timeout: 45_000 });
  await row.click();
  const drawer = page.getByRole('dialog').last();
  await expect(drawer.locator('[data-output]')).toContainText('No DRM key (fail closed)');
  await expect(drawer).toContainText('e2e-kms');
  await expect(drawer).toContainText('Nothing is published until the key provider answers');

  // The provider says the same in Settings, DRM: failing, one output on it, and the last error.
  await page.goto('/#/settings/drm');
  const kms = page.getByRole('table', { name: 'Key providers, live' }).locator('tr[data-provider="e2e-kms"]');
  await expect(kms).toContainText('Failing', { timeout: 30_000 });
  await expect(page.getByRole('table', { name: 'Key providers, live' }).locator('tr.note', { hasText: 'Last error' })).toBeVisible();
});

test('the DRM output and providers are removed again', async ({ page }) => {
  test.setTimeout(60_000);
  await login(page, 'admin');
  await page.goto('/#/streams/demo/outputs');
  await page.getByRole('button', { name: /^Edit output/ }).filter({ hasText: 'DASH' }).click();
  const drawer = page.getByRole('dialog').last();
  await drawer.getByRole('button', { name: 'Remove output' }).click();
  await page.locator('[data-confirm-action]').click();
  await reviewAndSave(page);
  await expect.poll(() => (streamsInFile().find((x) => x.id === 'demo')?.outputs ?? []).map((o) => o.type)).toEqual(['http_ts']);

  await page.goto('/#/settings/drm');
  for (const n of [2, 1]) {
    await page.getByRole('button', { name: `Remove key provider ${n}` }).click();
  }
  await reviewAndSave(page);
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  await expect.poll(() => providers().length).toBe(0);
});
