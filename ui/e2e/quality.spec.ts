// Quality monitoring settings: one switch, a row per check (title, help, and its numbers under
// them while it is on), the rest under More options. On a stream an empty value follows the server default; typing writes
// the override and only that is saved.
import { expect, test } from '@playwright/test';
import { configInFile, login, openAdvanced, reviewAndSave, settingsMenu, streamsInFile } from './helpers';

const stored = () => (streamsInFile().find((s) => s.id === 'demo') as unknown as { quality?: Record<string, unknown> }).quality;

test('stream: follows the server default until a value is typed, and saves only what changed', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/demo/settings');
  const quality = page.locator('[data-setting="quality"]').first();
  await expect(quality.getByText('Uses the server default: off.')).toBeVisible();
  await expect(quality.getByRole('switch', { name: 'Check picture and sound' })).toHaveAttribute('aria-checked', 'false');
  // Nothing opens below the switch while monitoring is off.
  await expect(page.getByRole('spinbutton', { name: /^Black picture: report after/ })).toBeHidden();

  await quality.getByRole('switch', { name: 'Check picture and sound' }).click();
  const black = page.getByRole('spinbutton', { name: /^Black picture: report after/ });
  await expect(black).toBeVisible();
  await expect(black).toHaveAttribute('placeholder', '2');
  await expect(page.getByRole('spinbutton', { name: /^Frozen picture: report after/ })).toHaveAttribute('placeholder', '5');
  await expect(page.getByRole('spinbutton', { name: /^Silence: level/ })).toHaveAttribute('placeholder', '-60');
  await expect(page.getByRole('spinbutton', { name: /^Loudness: target/ })).toHaveAttribute('placeholder', '-23');
  await black.fill('3');
  await page.getByRole('switch', { name: 'Check the sound' }).click();
  await expect(page.getByRole('spinbutton', { name: /^Silence: level/ })).toBeHidden();
  await reviewAndSave(page);
  await expect(page.getByText('Stream demo saved.')).toBeVisible();
  expect(stored()).toEqual({ enabled: true, audio: 'off', black: { min_duration_s: 3 } });

  // More options hold the modes, the keyframe interval, the black level and the track selection.
  await openAdvanced(page);
  for (const key of ['video_mode', 'audio_mode', 'keyframe_interval_s', 'black.threshold', 'video_pid', 'audio_pids', 'audio_languages']) {
    await expect(page.locator(`[data-setting="quality.${key}"]`), key).toBeAttached();
  }

  // Back to the default: nothing is stored.
  await page.reload();
  await page.locator('[data-setting="quality.black"]').getByRole('button', { name: 'Use the server default' }).click();
  await page.getByRole('switch', { name: 'Check the sound' }).click();
  await page.locator('[data-setting="quality"]').first().getByRole('button', { name: 'Use the server default' }).first().click();
  await reviewAndSave(page);
  await expect(page.getByText('Stream demo saved.')).toBeVisible();
  expect(stored()).toBeUndefined();
});

test('stream defaults: the same screen with a plain switch; streams follow it', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/settings/defaults');
  await expect(settingsMenu(page)).toBeVisible();
  const quality = page.locator('[data-setting="settings.quality"]').first();
  const sw = quality.getByRole('switch', { name: 'Check picture and sound' });
  await expect(sw).toHaveAttribute('aria-checked', 'false');
  await sw.click();
  await expect(page.getByRole('spinbutton', { name: /^Black picture: report after/ })).toBeVisible();
  await page.getByRole('spinbutton', { name: /^Frozen picture: report after/ }).fill('8');
  await reviewAndSave(page);
  await expect(page.getByText(/saved/i).first()).toBeVisible();
  await expect.poll(() => configInFile().settings?.quality).toEqual({ enabled: true, freeze: { min_duration_s: 8 } });

  // The stream shows what it follows.
  await page.goto('/#/streams/demo/settings');
  await expect(page.getByText('Uses the server default: on.')).toBeVisible();
  await expect(page.getByRole('spinbutton', { name: /^Frozen picture: report after/ })).toHaveAttribute('placeholder', '8');

  // Restore.
  await page.goto('/#/settings/defaults');
  await page.locator('[data-setting="quality.freeze"], [data-setting="settings.quality.freeze"]').getByRole('button', { name: 'Use the default' }).click();
  await page.locator('[data-setting="settings.quality"]').first().getByRole('switch', { name: 'Check picture and sound' }).click();
  await reviewAndSave(page);
  await expect(page.getByText(/saved/i).first()).toBeVisible();
  await expect.poll(() => configInFile().settings?.quality).toBeUndefined();
});
