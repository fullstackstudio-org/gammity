// Helpers shared by the dashboard specs (shell, streams, stream-detail, multiplexes, settings).
// The tests run against one server and one config file, in file order (see playwright.config.ts).
import { expect, type Browser, type Locator, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { pick } from './pick';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
// The data directory of the test server (see serve.mjs; GAMMITY_E2E_RUN_DIR overrides it).
export const RUN_DIR = process.env.GAMMITY_E2E_RUN_DIR ? resolve(process.env.GAMMITY_E2E_RUN_DIR) : join(here, '.run');
export const CONFIG = join(RUN_DIR, 'config.json');
export const SCHEMA = join(here, '..', '..', 'schema', 'gammity.schema.json');
// The password serve.mjs gives the three test users.
export const PASSWORD = 'e2e-password-1';

export interface Stream {
  id: string;
  name?: string;
  description?: string;
  inputs: { type: string; id: string; address?: string; port?: number }[];
  outputs?: { type: string; id: string }[];
}

export interface Multiplex {
  id: string;
  name?: string;
  tsid: number;
  onid: number;
  bitrate_kbps: number;
  services: { stream: string; service_id: number; lcn?: number }[];
}

export function multiplexesInFile(): Multiplex[] {
  return (JSON.parse(readFileSync(CONFIG, 'utf8')) as { multiplexes?: Multiplex[] }).multiplexes ?? [];
}

export function streamsInFile(): Stream[] {
  return (JSON.parse(readFileSync(CONFIG, 'utf8')) as { streams?: Stream[] }).streams ?? [];
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function configInFile(): Record<string, any> {
  return JSON.parse(readFileSync(CONFIG, 'utf8'));
}

export async function login(page: Page, user: string) {
  await page.goto('/');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('navigation', { name: 'Main menu' })).toBeVisible();
}

export async function signedIn(browser: Browser, user: string) {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, user);
  return page;
}

/** The review dialog of a change: its confirm button starts with "Save" and may name the impact. */
export async function confirmSave(page: Page) {
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: /^Save/ }).click();
}

/** The button that opens the review dialog: Save, on an entity page and in Settings. */
export const reviewButton = (page: Page) => page.getByRole('button', { name: 'Save', exact: true });

export async function reviewAndSave(page: Page) {
  await reviewButton(page).click();
  await confirmSave(page);
}

/** A tab of an entity page (a link in the tab bar under its title). */
export const sectionTab = (page: Page, label: string) =>
  page.getByRole('navigation', { name: /sections$/ }).getByRole('link', { name: new RegExp(`^${label}`) });

/** The bar at the bottom that counts the unsaved changes of all tabs. */
export const unsavedBar = (page: Page) => page.getByRole('region', { name: 'Unsaved changes' });

/** The vertical sub-navigation of Settings. */
export const settingsMenu = (page: Page) => page.getByRole('navigation', { name: 'Settings sections' });

/** Opens the Advanced section of the page (or of `within`, a drawer or dialog) when it is closed. */
export async function openAdvanced(page: Page, within?: Locator) {
  const scope = within ?? page;
  // A screen with form sections has a "More options" per section instead of one Advanced section.
  // Wait until the page shows one of the two before deciding which it is.
  const adv = scope.getByRole('button', { name: /^Advanced/ });
  await expect(adv.or(scope.locator('button[aria-expanded]').filter({ hasText: /More options/ })).first()).toBeVisible();
  if ((await adv.count()) === 0) {
    // Open them one at a time, outer ones first: a disclosure inside a closed one is inert until
    // its parent opens, and the page moves while one opens.
    for (let i = 0; i < 30; i++) {
      const next = scope.locator('button[aria-expanded="false"]:not([inert] *)').filter({ hasText: /More options|Scrambling/ }).first();
      if ((await next.count()) === 0 || !(await next.isVisible())) return;
      const controls = await next.getAttribute('aria-controls');
      await next.click();
      if (controls) await expect(scope.locator(`button[aria-controls="${controls}"]`)).toHaveAttribute('aria-expanded', 'true');
    }
    return;
  }
  const head = scope.getByRole('button', { name: /^Advanced/ }).first();
  if ((await head.getAttribute('aria-expanded')) !== 'true') await head.click();
  await expect(head).toHaveAttribute('aria-expanded', 'true');
}

export type WizardSource =
  | { kind: 'udp'; address: string; port: number }
  | { kind: 'srt'; host: string; port: number }
  | { kind: 'file'; path: string };

/** The new stream page: the current step (the others stay in the page, hidden) and the footer bar. */
export function newStreamPage(page: Page) {
  return {
    step: page.locator('.step:not([hidden])'),
    bar: page.getByRole('region', { name: 'New stream', exact: true }),
  };
}

/**
 * Walks the new stream page: the kind of source (a card) and its form, the default outputs, the
 * name and id, then "Create stream" on the last step and in the review dialog.
 */
export async function createStreamWithWizard(page: Page, o: { source: WizardSource; name: string; id: string }) {
  await page.goto('/#/streams/+new');
  const { step, bar } = newStreamPage(page);
  await expect(page.getByRole('heading', { name: /New stream/ })).toBeVisible();
  if (o.source.kind === 'file') {
    await step.getByRole('radio', { name: /^File/ }).click();
    await step.getByLabel('File path').fill(o.source.path);
  } else if (o.source.kind === 'udp') {
    await step.getByRole('radio', { name: /^UDP/ }).click();
    await step.getByLabel('Address').fill(o.source.address);
    await step.getByLabel('Port').fill(String(o.source.port));
  } else {
    await step.getByRole('radio', { name: /^SRT/ }).click();
    await step.getByLabel('Host').fill(o.source.host);
    await step.getByLabel('Port').fill(String(o.source.port));
  }
  await bar.getByRole('button', { name: 'Next' }).click();
  await bar.getByRole('button', { name: 'Next' }).click();
  await step.getByLabel('Name', { exact: true }).fill(o.name);
  await step.getByLabel(/^ID/).fill(o.id);
  await bar.getByRole('button', { name: 'Next' }).click();
  await bar.getByRole('button', { name: 'Create stream' }).click();
  const review = page.getByRole('dialog', { name: 'Create stream' });
  await expect(review).toBeVisible();
  await review.getByRole('button', { name: /^Create stream/ }).click();
  await expect(page.getByText(`Stream ${o.id} created.`)).toBeVisible();
}
