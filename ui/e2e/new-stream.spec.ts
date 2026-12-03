// The new stream page: Source, Outputs, Name & guide, Review. It writes nothing until "Create
// stream" (with the review dialog on, in that dialog). Against a real `gammity run` (see e2e/serve.mjs).
import { expect, test } from '@playwright/test';
import { login, signedIn, streamsInFile } from './helpers';

const fixture = () => String((streamsInFile().find((s) => s.id === 'demo')?.inputs[0] as { path?: string } | undefined)?.path);
type P = import('@playwright/test').Page;
/** The footer bar of the page: Cancel, Back, Next and Create stream. */
const wizard = (page: P) => page.getByRole('region', { name: 'New stream', exact: true });
/** The current step: the others stay in the page, hidden. */
const step = (page: P) => page.locator('.step:not([hidden])');
/** The kind cards of the Source step. */
const kind = (page: P, name: RegExp) => step(page).getByRole('radio', { name });

test('the wizard creates a file stream with HTTP-TS and HLS, and the review dialog shows the diff first', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByRole('link', { name: 'New stream' }).click();
  // A page, not a popup: its own header and breadcrumbs, the steps on top, the bar at the bottom.
  await expect(page).toHaveURL(/#\/streams\/\+new$/);
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(page.getByRole('heading', { name: /Streams.*New stream/ })).toBeVisible();
  await expect(page.getByRole('listitem').filter({ hasText: /^1\s*Source/ })).toHaveAttribute('aria-current', 'step');

  // 1. Source: the same cards as Add input; a file. Next waits for a source.
  await expect(kind(page, /^DVB/)).toBeVisible();
  await expect(kind(page, /^Another stream/)).toBeVisible();
  await kind(page, /^File/).click();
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
  await expect(step(page)).toContainText('Wizard channel');
  await expect(step(page)).toContainText('/play/wizard-channel');
  // The config is behind "Show the config".
  await expect(step(page).getByRole('group', { name: 'Changes' })).toHaveCount(0);
  await step(page).getByRole('button', { name: 'Show the config' }).click();
  await expect(step(page).getByRole('group', { name: 'Changes' })).toContainText('"id": "wizard-channel"');
  await wizard(page).getByRole('button', { name: 'Create stream' }).click();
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
  // The new stream's Overview shows its player.
  await expect(page.getByRole('region', { name: /^Player: / })).toBeVisible();

  const made = streamsInFile().find((s) => s.id === 'wizard-channel');
  expect(made?.name).toBe('Wizard channel');
  expect(made?.inputs[0]).toMatchObject({ type: 'file', path: fixture() });
  expect((made?.outputs ?? []).map((o) => o.type).sort()).toEqual(['hls', 'http_ts']);
});

test('a stream of another gammity server is picked from the merged catalogue', async ({ page }) => {
  // The catalogue of the other servers: one cluster node, one link upstream that is down.
  const asked: string[] = [];
  await page.route('**/api/v1/sources?*', async (route) => {
    const q = new URL(route.request().url()).searchParams.get('q') ?? '';
    asked.push(q);
    const all = [
      { stream: 'ch1', name: 'Channel One', category: null, provider: 'n0', provider_kind: 'node', provider_state: 'up', on_air: true, state: 'onair', stage: 'local', codecs: ['h264', 'aac'], transports: ['cluster'] },
      { stream: 'news', name: 'World News', category: null, provider: 'hq', provider_kind: 'upstream', provider_state: 'up', on_air: true, state: null, stage: null, codecs: ['hevc'], transports: ['http'] },
    ];
    const sources = all.filter((e) => q === '' || `${e.stream} ${e.name} ${e.provider} ${e.codecs.join(' ')}`.toLowerCase().includes(q.toLowerCase()));
    await route.fulfill({
      json: {
        ok: true,
        revision: '',
        data: {
          kind: 'gammity',
          sources,
          providers: [
            { id: 'n0', kind: 'node', state: 'up', streams: 1, error: null },
            { id: 'hq', kind: 'upstream', state: 'up', streams: 1, error: null },
            { id: 'n2', kind: 'node', state: 'down', streams: 0, error: 'its catalogue was not read yet' },
          ],
          truncated: false,
        },
      },
    });
  });
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await kind(page, /^External gammity/).click();
  const list = step(page).getByRole('group', { name: 'Streams of other gammity servers' });
  await expect(list.getByRole('button')).toHaveCount(2);
  // Each stream says where it comes from and what it carries; a provider that is down is told.
  await expect(list.getByRole('button', { name: /Channel One/ })).toContainText('Node n0');
  await expect(list.getByRole('button', { name: /Channel One/ })).toContainText('h264, aac');
  await expect(step(page).getByText('Node n2 is down')).toBeVisible();
  // The search goes to the server.
  await step(page).getByLabel('Search streams').fill('hevc');
  await expect(list.getByRole('button')).toHaveCount(1);
  expect(asked).toContain('hevc');
  // A link upstream: the stream comes over HTTP-TS.
  await list.getByRole('button', { name: /World News/ }).click();
  await expect(step(page).getByText('Transport: HTTP-TS over the link.')).toBeVisible();
  await expect(wizard(page).getByRole('button', { name: 'Next' })).toBeEnabled();
  // A cluster node: the transport is automatic.
  await step(page).getByLabel('Search streams').fill('');
  await list.getByRole('button', { name: /Channel One/ }).click();
  await expect(step(page).getByText('Inside the cluster the transport is chosen automatically.')).toBeVisible();
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await step(page).getByLabel('Name', { exact: true }).fill('From the cluster');
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  // The summary names the node and the stream there.
  await expect(step(page)).toContainText('n0 / ch1');
});

test('an id that is in use is refused on the Name step, and Back keeps what was chosen', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await kind(page, /^UDP/).click();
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
  await kind(page, /^File/).click();
  const path = step(page).getByLabel('File path');
  await path.pressSequentially('/tmp/typed.ts', { delay: 20 });
  await expect(path).toHaveValue('/tmp/typed.ts');
  await expect(path).toBeFocused();
});

test('a UDP multicast output starts with an address and port that no other stream uses', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await kind(page, /^File/).click();
  await step(page).getByLabel('File path').fill(fixture());
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await step(page).getByRole('checkbox', { name: /^UDP multicast/ }).check();
  await expect(step(page).getByLabel(/^Address/)).toHaveValue(/^239\.255\.0\.\d+$/);
  await expect(step(page).getByLabel(/^Port/)).toHaveValue('1234');
});

test('Cancel leaves the page and writes nothing', async ({ page }) => {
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
  await wizard(page).getByRole('button', { name: 'Create stream' }).click();
  const review = page.getByRole('dialog', { name: 'Create stream' });
  await expect(review.getByRole('group', { name: 'Changes' })).toContainText('"id": "wizard-channel-copy"');
  await review.getByRole('button', { name: /^Create stream/ }).click();
  await expect(page.getByText('Stream wizard-channel-copy created.')).toBeVisible();
  expect(streamsInFile().find((s) => s.id === 'wizard-channel-copy')?.outputs).toHaveLength(2);
});

test('an observer has no new stream page', async ({ browser }) => {
  const page = await signedIn(browser, 'observer');
  await page.goto('/#/streams/+new');
  await expect(page.getByText('Streams are added by an administrator.')).toBeVisible();
  await expect(wizard(page)).toHaveCount(0);
  await page.context().close();
});

test('the browser Back goes to the previous step, and leaving with entered data asks first', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams');
  await page.getByRole('link', { name: 'New stream' }).click();
  await kind(page, /^File/).click();
  await step(page).getByLabel('File path').fill('/tmp/back.ts');
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await expect(page.getByRole('listitem').filter({ hasText: /^2\s*Outputs/ })).toHaveAttribute('aria-current', 'step');
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await expect(page.getByRole('listitem').filter({ hasText: /^3\s*Name/ })).toHaveAttribute('aria-current', 'step');

  // Back goes to the previous step, the address stays.
  await page.goBack();
  await expect(page.getByRole('listitem').filter({ hasText: /^2\s*Outputs/ })).toHaveAttribute('aria-current', 'step');
  await wizard(page).getByRole('button', { name: 'Back' }).click();
  await expect(page.getByRole('listitem').filter({ hasText: /^1\s*Source/ })).toHaveAttribute('aria-current', 'step');
  await expect(step(page).getByLabel('File path')).toHaveValue('/tmp/back.ts');

  // From the first step Back leaves; with data entered it asks, and stays when refused.
  let asked = 0;
  page.once('dialog', (d) => {
    asked += 1;
    void d.dismiss();
  });
  await page.goBack();
  await expect.poll(() => asked).toBe(1);
  await expect(page).toHaveURL(/#\/streams\/\+new$/);
  await expect(step(page).getByLabel('File path')).toHaveValue('/tmp/back.ts');
  page.once('dialog', (d) => void d.accept());
  await wizard(page).getByRole('button', { name: 'Cancel' }).click();
  await expect(page).toHaveURL(/#\/streams$/);
});

test('a source kind is changed with "Choose another kind", and a backup source uses the same cards', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await kind(page, /^UDP/).click();
  await expect(step(page).getByLabel('Address')).toBeVisible();
  await expect(step(page).getByLabel('Protocol')).toHaveCount(0);
  await step(page).getByRole('button', { name: 'Choose another kind' }).click();
  await expect(kind(page, /^File/)).toBeVisible();
  await kind(page, /^File/).click();
  await step(page).getByLabel('File path').fill(fixture());
  await step(page).getByRole('button', { name: '+ Add backup source' }).click();
  await expect(step(page).getByRole('radio', { name: /^Picture/ })).toHaveCount(1);
});
