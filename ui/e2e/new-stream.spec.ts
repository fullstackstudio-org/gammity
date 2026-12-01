// The new stream wizard: Source, Outputs, Name & guide, Review. It writes nothing until "Create
// stream" in the review dialog. Against a real `gammity run` (see e2e/serve.mjs).
import { expect, test } from '@playwright/test';
import { login, signedIn, streamsInFile } from './helpers';

const fixture = () => String((streamsInFile().find((s) => s.id === 'demo')?.inputs[0] as { path?: string } | undefined)?.path);
const wizard = (page: import('@playwright/test').Page) => page.getByRole('dialog', { name: 'New stream' });
/** The current step: the others stay in the page, hidden. */
const step = (page: import('@playwright/test').Page) => wizard(page).locator('.step:not([hidden])');

test('the wizard creates a file stream with HTTP-TS and HLS, and the review dialog shows the diff first', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByRole('link', { name: 'New stream' }).click();
  await expect(wizard(page)).toBeVisible();
  await expect(wizard(page).getByRole('listitem').filter({ hasText: /^1\s*Source/ })).toHaveAttribute('aria-current', 'step');

  // 1. Source: a file. Next waits for a source.
  await step(page).getByRole('tab', { name: 'File' }).click();
  await expect(wizard(page).getByRole('button', { name: 'Next' })).toBeDisabled();
  await step(page).getByLabel('File path').fill(fixture());
  await wizard(page).getByRole('button', { name: 'Next' }).click();

  // 2. Outputs: HTTP-TS and HLS are on by default, the others are off.
  await expect(step(page).getByRole('checkbox', { name: /^HTTP-TS/ })).toBeChecked();
  await expect(step(page).getByRole('checkbox', { name: /^HLS/ })).toBeChecked();
  await expect(step(page).getByRole('checkbox', { name: /^DASH/ })).not.toBeChecked();
  await expect(step(page).getByRole('checkbox', { name: /^UDP multicast/ })).not.toBeChecked();
  await wizard(page).getByRole('button', { name: 'Next' }).click();

  // 3. Name & guide: the id follows the name.
  await step(page).getByLabel('Name', { exact: true }).fill('Wizard channel');
  await expect(step(page).getByLabel(/^ID/)).toHaveValue('wizard-channel');
  await wizard(page).getByRole('button', { name: 'Next' }).click();

  // 4. Review: a summary, then the review dialog with the diff.
  await expect(wizard(page)).toContainText('Wizard channel');
  await expect(wizard(page)).toContainText('/play/wizard-channel');
  await wizard(page).getByRole('button', { name: 'Review and create' }).click();
  const review = page.getByRole('dialog', { name: 'Create stream' });
  await expect(review).toBeVisible();
  const diff = review.getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('"id": "wizard-channel"');
  await expect(diff).toContainText('"type": "file"');
  await expect(diff).toContainText('"type": "http_ts"');
  await expect(diff).toContainText('"type": "hls"');
  // The server's plan says what it does to the running channels.
  await expect(review).toContainText(/wizard-channel/);

  // Nothing is written before it is confirmed.
  expect(streamsInFile().some((s) => s.id === 'wizard-channel')).toBe(false);
  await review.getByRole('button', { name: /^Create stream/ }).click();
  await expect(page.getByText('Stream wizard-channel created.')).toBeVisible();
  await expect(page).toHaveURL(/#\/streams\/wizard-channel$/);
  await expect(page.getByRole('heading', { name: 'Wizard channel' })).toBeVisible();
  // The new stream's Overview shows its pipeline.
  await expect(page.getByRole('region', { name: 'Pipeline' })).toBeVisible();

  const made = streamsInFile().find((s) => s.id === 'wizard-channel');
  expect(made?.name).toBe('Wizard channel');
  expect(made?.inputs[0]).toMatchObject({ type: 'file', path: fixture() });
  expect((made?.outputs ?? []).map((o) => o.type).sort()).toEqual(['hls', 'http_ts']);
});

test('an id that is in use is refused on the Name step, and Back keeps what was chosen', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await step(page).getByRole('tab', { name: 'Network' }).click();
  await step(page).getByLabel('Address').fill('127.0.0.1');
  await step(page).getByLabel('Port').fill('15100');
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  // Turn DASH on, HLS off.
  await step(page).getByRole('checkbox', { name: /^DASH/ }).check();
  await step(page).getByRole('checkbox', { name: /^HLS/ }).uncheck();
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await step(page).getByLabel(/^ID/).fill('demo');
  await expect(step(page).getByText(/already exists/)).toBeVisible();
  await expect(wizard(page).getByRole('button', { name: 'Next' })).toBeDisabled();
  await step(page).getByLabel(/^ID/).fill('wizard-udp');
  await wizard(page).getByRole('button', { name: 'Back' }).click();
  await expect(step(page).getByRole('checkbox', { name: /^DASH/ })).toBeChecked();
  await expect(step(page).getByRole('checkbox', { name: /^HLS/ })).not.toBeChecked();
  await wizard(page).getByRole('button', { name: 'Back' }).click();
  // The picker is still as it was left.
  await expect(step(page).getByLabel('Address')).toHaveValue('127.0.0.1');
  await expect(step(page).getByLabel('Port')).toHaveValue('15100');
});

test('typing a source is not interrupted: the picker stays while the source is typed', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await step(page).getByRole('tab', { name: 'File' }).click();
  const path = step(page).getByLabel('File path');
  await path.pressSequentially('/tmp/typed.ts', { delay: 20 });
  await expect(path).toHaveValue('/tmp/typed.ts');
  await expect(path).toBeFocused();
});

test('a UDP multicast output starts with an address and port that no other stream uses', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await step(page).getByRole('tab', { name: 'File' }).click();
  await step(page).getByLabel('File path').fill(fixture());
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await step(page).getByRole('checkbox', { name: /^UDP multicast/ }).check();
  await expect(step(page).getByLabel(/^Address/)).toHaveValue(/^239\.255\.0\.\d+$/);
  await expect(step(page).getByLabel(/^Port/)).toHaveValue('1234');
});

test('Cancel closes the wizard and writes nothing', async ({ page }) => {
  await login(page, 'admin');
  const before = streamsInFile().length;
  await page.goto('/#/streams/+new');
  await wizard(page).getByRole('button', { name: 'Cancel' }).click();
  await expect(page).toHaveURL(/#\/streams$/);
  expect(streamsInFile()).toHaveLength(before);
});

test('Duplicate opens the wizard at the name with a copy of the stream', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/wizard-channel');
  await page.getByRole('button', { name: 'More actions' }).click();
  await page.getByRole('menuitem', { name: 'Duplicate' }).click();
  await expect(page).toHaveURL(/#\/streams\/\+new\/wizard-channel$/);
  await expect(step(page).getByLabel('Name', { exact: true })).toHaveValue('Wizard channel (copy)');
  await expect(step(page).getByLabel(/^ID/)).toHaveValue('wizard-channel-copy');
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await wizard(page).getByRole('button', { name: 'Review and create' }).click();
  const review = page.getByRole('dialog', { name: 'Create stream' });
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"id": "wizard-channel-copy"');
  await review.getByRole('button', { name: /^Create stream/ }).click();
  await expect(page.getByText('Stream wizard-channel-copy created.')).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'wizard-channel-copy')?.outputs).toHaveLength(2);
});

test('an observer has no wizard', async ({ browser }) => {
  const page = await signedIn(browser, 'observer');
  await page.goto('/#/streams/+new');
  await expect(page.getByText('Streams are added by an administrator.')).toBeVisible();
  await expect(wizard(page)).toHaveCount(0);
  await page.context().close();
});
