// The Processing tab suggests PIDs from what the input delivers now. The demo stream is an
// H.264 + AAC file, so the PID fields list those streams; the language fields have nothing to
// suggest (the file carries no language) and keep their free-text hint.
import { expect, test } from '@playwright/test';
import { login } from './helpers';

test('PIDs of the input are suggested on focus, languages fall back to free text', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/processing');
  const keep = page.getByRole('combobox', { name: 'Keep only these PIDs' });
  await keep.click();
  await expect(page.getByRole('option').filter({ hasText: 'video h264' }).first()).toBeVisible();
  await expect(page.getByRole('option').filter({ hasText: 'audio aac' }).first()).toBeVisible();

  // Languages are free text: a plain list with an input, no suggestions.
  const audio = page.getByRole('textbox', { name: 'Audio languages to keep' });
  await audio.fill('xyz');
  await expect(audio).toHaveValue('xyz');
});

test('the selector builder resolves a selector against the live stream', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/processing');
  const section = page.locator('[data-setting="processing.keep_pids"]');
  await section.getByRole('button', { name: 'Build a selector' }).click();
  const builder = section.getByTestId('pid-builder');
  await builder.getByLabel('Kind').selectOption('audio');
  await expect(builder.getByLabel('Selector')).toHaveValue('audio');
  await expect(builder.getByTestId('pid-result')).toContainText('Matches 257 — audio aac');
  // A kind the stream does not have, and a fallback after it.
  await builder.getByLabel('Kind').selectOption('teletext');
  await expect(builder.getByTestId('pid-result')).toHaveText('Matches nothing in the stream now');
  await builder.getByRole('button', { name: 'Add fallback' }).click();
  await builder.getByLabel('Kind').nth(1).selectOption('video');
  await expect(builder.getByLabel('Selector')).toHaveValue('teletext | video');
  await expect(builder.getByTestId('pid-result')).toContainText('Uses fallback 2: video → 256 — video h264');
  await builder.getByRole('button', { name: 'Add', exact: true }).click();
  await expect(section.getByText('teletext | video')).toBeVisible();
});

test('a pid_map rule warns when an earlier rule maps the same PID', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/processing');
  const map = page.locator('[data-setting="processing.pid_map"]');
  await page.getByRole('button', { name: 'More options' }).nth(1).click();
  for (let i = 0; i < 2; i++) {
    await map.getByRole('button', { name: /^Add/ }).first().click();
    await map.getByRole('button', { name: 'Build a selector' }).nth(i).click();
    const builder = map.getByTestId('pid-builder');
    await builder.getByLabel('Kind').selectOption('audio');
    if (i === 1) await expect(map.getByTestId('pid-earlier')).toContainText('Rule 1 already maps this PID');
    await builder.getByRole('button', { name: 'Use', exact: true }).click();
  }
});
