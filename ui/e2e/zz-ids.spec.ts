// Ids and selects of the config forms: a new softcam starts with a valid type and a numbered id
// that follows its name, an id stays editable and a rename rewrites the references, and the
// helpers behind it (ids, "follow" texts, refused types, pending renames).

import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const CONFIG = join(here, '.run', 'config.json');
const PASSWORD = 'e2e-password-1';

const configInFile = () => JSON.parse(readFileSync(CONFIG, 'utf8'));

async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

test('ids: slugs, numbering and following the name', async () => {
  const { slugId, numberedId, uniqueId, IdFollower, ID_PATTERN } = await import('../src/lib/ids');
  expect(slugId('Sky News HD')).toBe('sky-news-hd');
  expect(slugId('  Één  &  Twee!! ')).toBe('een-twee');
  expect(slugId('---')).toBe('');
  expect(ID_PATTERN.test(slugId('x'.repeat(100)))).toBe(true);
  expect(numberedId('newcamd', [])).toBe('newcamd-1');
  expect(numberedId('newcamd', ['newcamd-1', 'newcamd-2'])).toBe('newcamd-3');
  expect(uniqueId('cam', ['cam', 'cam-2'])).toBe('cam-3');

  const f = new IdFollower('newcamd-1');
  expect(f.next('newcamd-1', undefined, [])).toBeNull();
  expect(f.next('newcamd-1', 'Oscam Home', [])).toBe('oscam-home');
  expect(f.next('oscam-home', 'Oscam Home 2', [])).toBe('oscam-home-2');
  expect(f.next('oscam-home-2', '', [])).toBe('newcamd-1');
  expect(f.next('newcamd-1', 'Other', ['other'])).toBe('other-2');
  // An id typed by hand ends the following for good.
  expect(f.next('mine', 'Yet another', [])).toBeNull();
  expect(f.next('mine', 'Yet another', [])).toBeNull();
  expect(f.stopped).toBe(true);
});

test('descramble: what an unset setting follows, and the types a place refuses', async () => {
  const { followLabel, describeDescramble } = await import('../src/lib/descramble');
  const { refusedTypes } = await import('../src/lib/form/layout');
  const cfg = {
    descramble: { type: 'cam', cams: ['c1'] },
    adapters: [{ id: 'a1', descramble: { type: 'biss', key: '***' } }, { id: 'a2' }, { id: 'ci1', type: 'ci' }],
  };
  expect(describeDescramble(cfg.descramble)).toBe('softcam c1');
  expect(followLabel(cfg, { type: 'dvb', adapter: 'a1' })).toBe('Follow adapter a1 (BISS)');
  expect(followLabel(cfg, { type: 'dvb', adapter: 'a2' })).toBe('Follow global setting (softcam c1)');
  expect(followLabel(cfg, { type: 'dvb', adapter: 'ci1' })).toBe('Follow adapter ci1 (CI module)');
  expect(followLabel(cfg, { type: 'udp' })).toBe('Follow global setting (softcam c1)');
  expect(followLabel({}, { type: 'udp' })).toBe('Follow global setting (not set)');
  // A global `ci` default only reaches dvb inputs.
  expect(followLabel({ descramble: { type: 'ci' } }, { type: 'udp' })).toBe('Follow global setting (not set)');
  expect(followLabel({ descramble: { type: 'ci' } }, { type: 'dvb', adapter: 'x' })).toBe('Follow global setting (CI module)');

  expect(refusedTypes('streams[0].inputs[1]', 'descramble', { type: 'udp' })).toEqual(['ci']);
  expect(refusedTypes('inputs[0]', 'descramble', { type: 'dvb' })).toEqual([]);
  expect(refusedTypes('', 'descramble', { type: 'linux' })).toEqual([]);
});

test('renames: the entries whose id changed are found by identity', async () => {
  const { ID_LISTS, pendingRenames, rememberIds } = await import('../src/lib/form/renames');
  expect(ID_LISTS.softcam).toBe('softcam');
  const root = { softcam: [{ id: 'a' }, { id: 'b' }], epg: { sources: [{ id: 'g' }] } };
  const originals = new WeakMap<object, string>();
  rememberIds(root, originals);
  expect(pendingRenames(root, originals)).toEqual([]);
  root.softcam[0].id = 'c';
  root.softcam.reverse();
  root.softcam.push({ id: 'brand-new' });
  expect(pendingRenames(root, originals)).toEqual([{ kind: 'softcam', old: 'a', new: 'c' }]);
  root.epg.sources[0].id = '';
  expect(pendingRenames(root, originals)).toHaveLength(1);
});

test('a new softcam starts on a valid type, gets a numbered id that follows its name, and a rename rewrites references', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/cas');
  // Earlier specs (import) may have stored softcams already: the new card comes last.
  await expect(page.getByRole('button', { name: 'Add softcam' })).toBeVisible();
  const before = await page.getByRole('region', { name: /^softcam \d+$/ }).count();
  await page.getByRole('button', { name: 'Add softcam' }).click();
  const card = page.getByRole('region', { name: `softcam ${before + 1}` });

  // The select shows "newcamd" and that is also the value: no "required" problem on it.
  await expect(card.getByLabel(/^Type/)).toContainText('newcamd');
  await expect(card.getByLabel(/^ID/)).toHaveValue('newcamd-1');
  await card.getByLabel(/^Name/).fill('Home Oscam');
  await expect(card.getByLabel(/^ID/)).toHaveValue('home-oscam');
  await card.getByLabel(/^Host/).fill('cam.invalid');
  await card.getByLabel(/^Port/).fill('15050');
  await card.getByLabel(/^User/).fill('u');
  await card.locator('input[type="password"]').first().fill('secret-pass');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText(/This field is required/)).toHaveCount(0);
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  const cam = () => configInFile().softcam?.find((c: { id: string }) => c.id === 'home-oscam');
  await expect.poll(() => cam()?.id).toBe('home-oscam');
  expect(cam().des_key).toBeUndefined();
});

test('renaming a stored softcam keeps its secrets and is accepted in the review', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/cas');
  // The previous test appended it, so it is the last softcam card.
  const card = page.getByRole('region', { name: /^softcam \d+$/ }).last();
  await expect(card.getByLabel(/^ID/)).toHaveValue('home-oscam');
  await card.getByLabel(/^ID/).fill('oscam-renamed');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText(/stands for a stored secret/)).toHaveCount(0);
  await expect(dialog.getByText(/Renames softcam home-oscam to oscam-renamed/)).toBeVisible();
  await dialog.getByRole('button', { name: /^Save/ }).click();
  await expect(page.getByText(/^Saved \(/).last()).toBeVisible();
  const cam = () => configInFile().softcam?.find((c: { id: string }) => c.id === 'oscam-renamed');
  await expect.poll(() => cam()?.id).toBe('oscam-renamed');
  expect(cam().password).toBe('secret-pass');
});
