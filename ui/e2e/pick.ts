// Helpers for the searchable selects (form/SearchableSelect.svelte) in the end-to-end tests.

import type { Locator, Page } from '@playwright/test';

/** Opens the searchable select and clicks the option whose text matches. */
export async function pick(page: Page, combobox: Locator, option: string | RegExp): Promise<void> {
  await combobox.click();
  await page.getByRole('listbox').getByRole('option', { name: option }).first().click();
}
