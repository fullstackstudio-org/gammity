// The capture device picker of the new stream wizard (AD-74), with a mocked device listing: the
// server of the test run has no webcam (and on a host that is not Linux refuses capture inputs),
// so the wizard is driven up to the review dialog, which shows the input the picker made.
import { expect, test, type Page } from '@playwright/test';
import { login } from './helpers';

const wizard = (page: Page) => page.getByRole('region', { name: 'New stream', exact: true });
const step = (page: Page) => page.locator('.step:not([hidden])');
const kind = (page: Page, name: RegExp) => step(page).getByRole('radio', { name });
const anotherKind = (page: Page) => step(page).getByRole('button', { name: 'Choose another kind' });

const BY_ID = '/dev/v4l/by-id/usb-046d_HD_Pro_Webcam_C920-video-index0';
const size = (width: number, height: number) => ({ width, height });
const format = (name: string, config: string | null, kind: string, description: string, sizes: { width: number; height: number }[]) => ({
  kind,
  name,
  config_format: config,
  description,
  emulated: false,
  sizes,
});
const SIZES = [size(640, 480), size(1280, 720), size(1920, 1080), size(2560, 1440)];

const devices = (overrides: Record<string, unknown> = {}) => ({
  supported: true,
  ffmpeg: true,
  warnings: [],
  video: [
    {
      path: '/dev/video0',
      name: 'HD Pro Webcam C920',
      driver: 'uvcvideo',
      bus: 'usb:1-2',
      by_id: [BY_ID],
      by_path: [],
      in_use_by: null,
      error: null,
      audio_hint: 'hw:CARD=C920,DEV=0',
      formats: [
        format('yuyv422', 'yuyv', 'raw', 'YUYV 4:2:2', SIZES),
        format('h264', 'h264', 'compressed', 'H.264', SIZES.slice(0, 3)),
        format('mjpeg', 'mjpeg', 'compressed', 'Motion-JPEG', SIZES),
      ],
    },
    {
      path: '/dev/video2',
      name: 'Cam Link 4K',
      driver: 'uvcvideo',
      bus: 'usb:1-3',
      by_id: [],
      by_path: [],
      in_use_by: 'hdmi/usb',
      error: null,
      audio_hint: null,
      formats: [],
    },
  ],
  audio: [
    { name: 'hw:CARD=C920,DEV=0', description: 'HD Pro Webcam C920, USB Audio', in_use_by: null },
    { name: 'hw:CARD=PCH,DEV=0', description: 'HDA Intel PCH, ALC3246 Analog', in_use_by: null },
  ],
  ...overrides,
});

async function mock(page: Page, data: unknown) {
  await page.route('**/api/v1/capture/devices', (route) => route.fulfill({ json: { ok: true, revision: '', data } }));
}

test('a capture device is picked with its format, size, frame rate and sound card', async ({ page }) => {
  await mock(page, devices());
  await login(page, 'admin');
  await page.goto('/#/streams/+new');
  await kind(page, /^Capture device/).click();

  // The devices of the server; the one an input holds is listed but cannot be taken.
  const list = step(page).getByRole('group', { name: 'Capture devices' });
  await expect(list.getByRole('button')).toHaveCount(2);
  await expect(list.getByRole('button', { name: /Cam Link 4K/ })).toBeDisabled();
  await expect(list.getByRole('button', { name: /Cam Link 4K/ })).toContainText('in use by hdmi/usb');
  await expect(wizard(page).getByRole('button', { name: 'Next' })).toBeDisabled();

  // The webcam: a stable by-id path, H.264 first (the camera encodes it itself), full HD at most,
  // and the sound card of the same USB device.
  await list.getByRole('button', { name: /HD Pro Webcam C920/ }).click();
  await expect(list.getByRole('button', { name: /HD Pro Webcam C920/ })).toContainText(BY_ID);
  await expect(step(page).getByLabel('Format')).toHaveValue('h264');
  await expect(step(page).getByLabel('Size')).toHaveValue('1920x1080');
  await expect(step(page).getByRole('combobox', { name: 'Audio device' })).toHaveValue('hw:CARD=C920,DEV=0');
  await expect(step(page).getByText('passes it through without encoding again')).toBeVisible();
  await expect(wizard(page).getByRole('button', { name: 'Next' })).toBeEnabled();

  // Motion-JPEG at 1280x720 and 30 fps: the size stays valid across the format change.
  await step(page).getByLabel('Format').selectOption('mjpeg');
  await expect(step(page).getByLabel('Size')).toHaveValue('1920x1080');
  await expect(step(page).getByText('ffmpeg encodes the picture to H.264')).toBeVisible();
  await step(page).getByLabel('Size').selectOption('1280x720');
  await step(page).getByLabel('Frame rate').selectOption('30');

  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await step(page).getByLabel('Name', { exact: true }).fill('Webcam');
  await wizard(page).getByRole('button', { name: 'Next' }).click();
  await wizard(page).getByRole('button', { name: 'Create stream' }).click();

  // The review dialog shows the input the picker made; nothing is written before it is confirmed.
  const review = page.getByRole('dialog', { name: 'Create stream' });
  await expect(review).toBeVisible();
  const diff = review.getByRole('group', { name: 'Changes' });
  await expect(diff).toContainText('"type": "capture"');
  await expect(diff).toContainText(`"video_device": "${BY_ID}"`);
  await expect(diff).toContainText('"audio_device": "hw:CARD=C920,DEV=0"');
  await expect(diff).toContainText('"format": "mjpeg"');
  await expect(diff).toContainText('"width": 1280');
  await expect(diff).toContainText('"height": 720');
  await expect(diff).toContainText('"fps": 30');
});

test('the picker says what is missing: no device, no ffmpeg listing, no Linux', async ({ page }) => {
  await login(page, 'admin');
  await page.goto('/#/streams/+new');

  await mock(page, devices({ video: [], audio: [] }));
  await kind(page, /^Capture device/).click();
  await expect(step(page).getByText('No capture device found.')).toBeVisible();
  await expect(step(page).getByRole('button', { name: 'Look again' })).toBeVisible();

  // Another platform: the picker explains instead of listing.
  await page.unroute('**/api/v1/capture/devices');
  await mock(page, devices({ supported: false, video: [], audio: [], warnings: ['capture devices need Linux (V4L2 and ALSA)'] }));
  await anotherKind(page).click();
  await kind(page, /^File/).click();
  await anotherKind(page).click();
  await kind(page, /^Capture device/).click();
  await expect(step(page).getByText('Capture devices need Linux.')).toBeVisible();

  // A listing that fails is told, not hidden.
  await page.unroute('**/api/v1/capture/devices');
  await page.route('**/api/v1/capture/devices', (route) =>
    route.fulfill({ status: 500, json: { ok: false, error: { code: 'internal', message: 'probe failed' } } }),
  );
  await anotherKind(page).click();
  await kind(page, /^File/).click();
  await anotherKind(page).click();
  await kind(page, /^Capture device/).click();
  await expect(step(page).getByText(/Could not list the capture devices/)).toBeVisible();
});
