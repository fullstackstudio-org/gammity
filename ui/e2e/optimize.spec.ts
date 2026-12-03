// Settings, Optimize: the report of host checks. GET and POST /system/optimize are mocked (what the
// real server finds depends on the machine the tests run on); the page, its roles and the copy
// buttons are real. The checks themselves are tested in the gammity-api crate.
import { expect, test, type Page, type Route } from '@playwright/test';
import { login } from './helpers';

interface Check {
  id: string;
  category: 'network' | 'system' | 'gpu' | 'dvb';
  title: string;
  status: 'ok' | 'warn' | 'fail' | 'info' | 'unknown';
  current: string;
  recommended?: string;
  detail: string;
  fix?: { text: string; command?: string; docs?: string };
}

const CHECKS: Check[] = [
  {
    id: 'network.rmem',
    category: 'network',
    title: 'Receive socket buffers',
    status: 'warn',
    current: 'rmem_max 208 KiB, rmem_default 208 KiB',
    recommended: 'rmem_max 64 MiB, rmem_default 4 MiB',
    detail: 'rmem_max caps the receive buffer of every UDP, RTP and SRT input.',
    fix: {
      text: 'Set the values now with sysctl, or run the tune script, which sets every recommended value and keeps it: sudo bash tune.sh install',
      command: 'sudo sysctl -w net.core.rmem_max=67108864 net.core.rmem_default=4194304',
      docs: 'https://gammity.com/docs/quick-start/tune',
    },
  },
  {
    id: 'network.udp_drops',
    category: 'network',
    title: 'UDP datagrams dropped on full buffers',
    status: 'fail',
    current: 'rising: 50 dropped in the last 60 s (150 since boot)',
    recommended: '0 new drops',
    detail: 'Every datagram counted here arrived at a socket whose receive buffer was full.',
    fix: { text: 'Raise the socket buffers.', command: 'nstat -az UdpRcvbufErrors' },
  },
  { id: 'network.wmem', category: 'network', title: 'Send socket buffers', status: 'ok', current: 'wmem_max 64 MiB, wmem_default 1 MiB', recommended: 'wmem_max 64 MiB, wmem_default 1 MiB', detail: 'wmem_max caps the send buffer.' },
  { id: 'system.time_sync', category: 'system', title: 'Time synchronisation', status: 'ok', current: 'systemd-timesyncd, synchronised', detail: '' },
  { id: 'system.swap', category: 'system', title: 'Swap use', status: 'info', current: '1 GiB of 2 GiB in use', detail: 'A host that swaps while carrying streams adds latency.' },
  {
    id: 'gpu.nvidia_sessions',
    category: 'gpu',
    title: 'NVENC session limit of consumer cards',
    status: 'info',
    current: 'NVIDIA GeForce GTX 1080 Ti; whether the limit is lifted: unknown',
    detail: 'NVIDIA limits a GeForce card to a few concurrent encode sessions.',
    fix: { text: 'The community project nvidia-patch (https://github.com/keylase/nvidia-patch) removes the limit. It is a third-party patch: evaluate it yourself.' },
  },
  { id: 'gpu.ffmpeg', category: 'gpu', title: 'ffmpeg', status: 'ok', current: '8.0.1 at /usr/bin/ffmpeg', detail: '' },
  { id: 'dvb.firmware', category: 'dvb', title: 'DVB firmware errors in the kernel log', status: 'unknown', current: 'the kernel log is not readable without root; look yourself with: dmesg | grep -i firmware', detail: '' },
];

function report(checks: Check[], at = 1_700_000_000_000) {
  const count = (s: Check['status']) => checks.filter((c) => c.status === s).length;
  return {
    generated_at_ms: at,
    platform: 'linux',
    summary: { ok: count('ok'), warn: count('warn'), fail: count('fail'), info: count('info'), unknown: count('unknown') },
    checks,
  };
}

const json = (data: unknown) => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision: 'r' }) });

interface Mock {
  gets: number;
  refreshes: number;
}

async function mockOptimize(page: Page, afterRefresh: Check[]): Promise<Mock> {
  const mock: Mock = { gets: 0, refreshes: 0 };
  await page.route('**/api/v1/system/optimize', async (route: Route) => {
    mock.gets += 1;
    await route.fulfill(json(report(CHECKS)));
  });
  await page.route('**/api/v1/system/optimize/refresh', async (route: Route) => {
    mock.refreshes += 1;
    await route.fulfill(json(report(afterRefresh, 1_700_000_100_000)));
  });
  return mock;
}

test('the report shows a summary and the checks by category, problems first', async ({ page }) => {
  await mockOptimize(page, CHECKS);
  await login(page, 'operator');
  await page.goto('/#/settings/optimize');

  await expect(page.getByRole('heading', { name: 'Optimize', level: 2 })).toBeVisible();
  await expect(page.getByTestId('optimize-summary')).toHaveText('3 ok, 1 warning, 1 problem (2 notes, 1 not checked)');
  for (const name of ['Network', 'System', 'GPU and transcoding', 'DVB']) {
    await expect(page.getByRole('heading', { name, level: 4 })).toBeVisible();
  }
  // Inside Network the problem comes before the warning, and the fine row last.
  const ids = await page.locator('#cat-network ~ ul details, section[aria-labelledby="cat-network"] details').evaluateAll((els) => els.map((e) => e.getAttribute('data-id')));
  expect(ids).toEqual(['network.udp_drops', 'network.rmem', 'network.wmem']);
  // The status is a word, not only a colour.
  await expect(page.locator('details[data-id="network.udp_drops"] summary')).toContainText('Problem');
  await expect(page.locator('details[data-id="network.rmem"] summary')).toContainText('Warning');
  await expect(page.locator('details[data-id="dvb.firmware"] summary')).toContainText('Could not check: the kernel log is not readable without root');
  // The tune script is offered with its guide.
  await expect(page.getByRole('link', { name: 'Read the guide' })).toHaveAttribute('href', 'https://gammity.com/docs/quick-start/tune');
});

test('a row opens to the detail, the fix and a command that can be copied', async ({ page, context }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']).catch(() => undefined);
  await mockOptimize(page, CHECKS);
  await login(page, 'operator');
  await page.goto('/#/settings/optimize');

  const row = page.locator('details[data-id="network.rmem"]');
  await expect(row.locator('.body')).toBeHidden();
  await row.locator('summary').click();
  await expect(row.getByText('rmem_max caps the receive buffer')).toBeVisible();
  await expect(row.locator('pre')).toHaveText('sudo sysctl -w net.core.rmem_max=67108864 net.core.rmem_default=4194304');
  await expect(row.getByRole('link', { name: 'Documentation' })).toHaveAttribute('href', 'https://gammity.com/docs/quick-start/tune');

  await row.getByRole('button', { name: 'Copy the command for Receive socket buffers' }).click();
  await expect(page.getByText('Command copied.')).toBeVisible();

  // An address in a fix text is a link, and a fix without a command shows none.
  const gpu = page.locator('details[data-id="gpu.nvidia_sessions"]');
  await gpu.locator('summary').click();
  await expect(gpu.getByRole('link', { name: 'https://github.com/keylase/nvidia-patch' })).toHaveAttribute('href', 'https://github.com/keylase/nvidia-patch');
  await expect(gpu.locator('pre')).toHaveCount(0);
  await expect(gpu.getByText('third-party patch')).toBeVisible();
});

test('refresh reads the host again and shows the new report', async ({ page }) => {
  const fixed = CHECKS.map((c) => (c.id === 'network.rmem' || c.id === 'network.udp_drops' ? { ...c, status: 'ok' as const, fix: undefined } : c));
  const mock = await mockOptimize(page, fixed);
  await login(page, 'operator');
  await page.goto('/#/settings/optimize');
  await expect(page.getByTestId('optimize-summary')).toContainText('1 problem');

  await page.getByRole('button', { name: 'Refresh' }).click();
  await expect(page.getByTestId('optimize-summary')).toHaveText('5 ok, 0 warnings, 0 problems (2 notes, 1 not checked)');
  expect(mock.refreshes).toBe(1);
});

test('an observer reads the report but cannot refresh', async ({ page }) => {
  const mock = await mockOptimize(page, CHECKS);
  await login(page, 'observer');
  await page.goto('/#/settings/optimize');
  await expect(page.getByTestId('optimize-summary')).toContainText('1 problem');
  await expect(page.getByRole('button', { name: 'Refresh' })).toBeDisabled();
  expect(mock.refreshes).toBe(0);
});

test('a server that cannot answer is said so', async ({ page }) => {
  await page.route('**/api/v1/system/optimize', (route) =>
    route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code: 'optimize_failed', message: 'the host checks could not run', details: [] } }) }),
  );
  await login(page, 'admin');
  await page.goto('/#/settings/optimize');
  await expect(page.getByRole('alert')).toContainText('the host checks could not run');
});

test('the Optimize section is in the Settings menu after System and Features', async ({ page }) => {
  await mockOptimize(page, CHECKS);
  await login(page, 'admin');
  await page.goto('/#/settings/system');
  const links = await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('link').allTextContents();
  // System, then (the Transcoding profiles page) the Features section, then Optimize straight after it.
  expect(links.indexOf('System')).toBeGreaterThanOrEqual(0);
  expect(links.indexOf('Features')).toBeGreaterThan(links.indexOf('System'));
  expect(links.slice(links.indexOf('System') + 1, links.indexOf('Features'))).toEqual(['Transcoding profiles']);
  expect(links.indexOf('Optimize')).toBe(links.indexOf('Features') + 1);
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('link', { name: 'Optimize' }).click();
  await expect(page).toHaveURL(/#\/settings\/optimize$/);
});
