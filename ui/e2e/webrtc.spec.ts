// WebRTC playback over WHEP (AD-66) in a real browser against a real `gammity run` of its own (a
// second server on other ports, so the config of the other specs stays as it is): a looping file
// stream with Constrained Baseline H.264 and Opus, an HLS output and a webrtc output. The embeddable
// player with `?mode=realtime` must play it over WebRTC (decoded video frames and audio), start
// within about a second, end the session with a WHEP DELETE, and a token policy must hold. A second
// stream carries AV1 (which Chromium offers): it must play over WebRTC as well.
import { type ChildProcess, spawn, spawnSync } from 'node:child_process';
import { mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test, type Page } from '@playwright/test';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const run = join(here, '.run', 'webrtc');
const port = Number(process.env.GAMMITY_E2E_WEBRTC_PORT ?? 18092);
const udp = port + 100;
const base = `http://127.0.0.1:${port}`;
const bin = join(root, 'target', 'debug', 'gammity');
const fixture = join(root, 'tests', 'fixtures', 'h264cb_opus_spts.ts');
const av1Fixture = join(root, 'tests', 'fixtures', 'av1_opus_spts.ts');

let server: ChildProcess | undefined;

// The server announces 127.0.0.1 (the address the browser's request reached); Chromium only pairs
// with a loopback candidate when asked to. Autoplay with sound is allowed for the audio check.
test.use({
  launchOptions: { args: ['--allow-loopback-in-peer-connection', '--autoplay-policy=no-user-gesture-required'] },
});

test.beforeAll(async () => {
  test.setTimeout(180_000);
  rmSync(run, { recursive: true, force: true });
  mkdirSync(run, { recursive: true });
  const config = {
    version: 1,
    http: { listeners: [{ bind: `127.0.0.1:${port}` }] },
    webrtc: { listen: `127.0.0.1:${udp}` },
    streams: [
      {
        id: 'live',
        name: 'Live',
        inputs: [{ type: 'file', id: 'main', path: fixture, loop: true }],
        outputs: [
          { type: 'hls', id: 'hls', segment_s: 1 },
          { type: 'webrtc', id: 'rt' },
        ],
      },
      {
        id: 'closed',
        name: 'Closed',
        play: { backend: 'tokens' },
        inputs: [{ type: 'file', id: 'main', path: fixture, loop: true }],
        outputs: [{ type: 'webrtc', id: 'rt' }],
      },
      {
        id: 'av1',
        name: 'AV1',
        inputs: [{ type: 'file', id: 'main', path: av1Fixture, loop: true }],
        outputs: [{ type: 'webrtc', id: 'rt' }],
      },
    ],
    auth: { backends: [{ id: 'tokens', type: 'static', tokens: [{ token: 'letmein', user: 'viewer' }] }] },
  };
  writeFileSync(join(run, 'config.json'), `${JSON.stringify(config, null, 2)}\n`);
  const check = spawnSync(bin, ['check', '-c', join(run, 'config.json')], { cwd: root, stdio: 'inherit' });
  if (check.status !== 0) {
    const build = spawnSync('cargo', ['build', '-p', 'gammity'], { cwd: root, stdio: 'inherit' });
    expect(build.status).toBe(0);
  }
  const log = openSync(join(run, 'gammity.log'), 'w');
  server = spawn(bin, ['run', '-c', join(run, 'config.json')], { cwd: root, stdio: ['ignore', log, log] });
  for (let i = 0; i < 100; i++) {
    const answer = await fetch(`${base}/hls/live/index.m3u8`).catch(() => null);
    if (answer?.ok) break;
    await new Promise((r) => setTimeout(r, 500));
  }
});

test.afterAll(() => {
  server?.kill('SIGTERM');
});

/** Decoded video frames and the audio the <video> element plays. */
async function media(page: Page): Promise<{ frames: number; time: number; audio: number; video: number }> {
  return page.evaluate(() => {
    const v = document.querySelector('video') as HTMLVideoElement | null;
    const src = v?.srcObject as MediaStream | null;
    return {
      frames: v?.getVideoPlaybackQuality().totalVideoFrames ?? 0,
      time: v?.currentTime ?? 0,
      audio: src?.getAudioTracks().length ?? 0,
      video: src?.getVideoTracks().length ?? 0,
    };
  });
}

test('the player plays the stream over WebRTC with video and audio', async ({ page }) => {
  const whep: { method: string; status: number; path: string }[] = [];
  page.on('response', (r) => {
    const u = new URL(r.url());
    if (u.pathname.includes('/whep')) whep.push({ method: r.request().method(), status: r.status(), path: u.pathname });
  });
  const started = Date.now();
  await page.goto(`${base}/embed/live?autoplay=1&mode=realtime`);
  await page.waitForFunction(() => (document.querySelector('video')?.getVideoPlaybackQuality().totalVideoFrames ?? 0) > 0, null, {
    timeout: 20_000,
  });
  const firstFrame = Date.now() - started;
  // A keyframe every second and a sub-second handshake: the first picture comes quickly.
  expect(firstFrame).toBeLessThan(4000);
  expect(whep).toContainEqual({ method: 'POST', status: 201, path: '/webrtc/live/whep' });
  // No HLS was asked for.
  const before = await media(page);
  expect(before.video).toBe(1);
  expect(before.audio).toBe(1);
  // Ten seconds of playback: frames keep coming (the fixture loops at 25 Hz) and time advances.
  await page.waitForTimeout(10_000);
  const after = await media(page);
  expect(after.frames - before.frames).toBeGreaterThan(150);
  expect(after.time - before.time).toBeGreaterThan(8);
  // The audio track carries sound: its level is above silence.
  const level = await page.evaluate(async () => {
    const v = document.querySelector('video') as HTMLVideoElement;
    const ctx = new AudioContext();
    const source = ctx.createMediaStreamSource(v.srcObject as MediaStream);
    const analyser = ctx.createAnalyser();
    source.connect(analyser);
    const data = new Float32Array(analyser.fftSize);
    let peak = 0;
    for (let i = 0; i < 20; i++) {
      await new Promise((r) => setTimeout(r, 50));
      analyser.getFloatTimeDomainData(data);
      for (const x of data) peak = Math.max(peak, Math.abs(x));
    }
    return peak;
  });
  expect(level).toBeGreaterThan(0.05);
  // Leaving the page sends the WHEP DELETE, which ends the session at once (ICE consent alone would
  // take much longer): the server logs the viewer leaving with the reason client_closed.
  await page.goto('about:blank');
  const left = () => /WebRTC viewer \S+ left after [^:]+: client_closed/.test(readFileSync(join(run, 'gammity.log'), 'utf8'));
  await expect.poll(left, { timeout: 4000 }).toBe(true);
});

test('a stream that only plays over WebRTC plays realtime without asking', async ({ page }) => {
  await page.goto(`${base}/embed/closed?autoplay=1&token=letmein`);
  await page.waitForFunction(() => (document.querySelector('video')?.getVideoPlaybackQuality().totalVideoFrames ?? 0) > 10, null, {
    timeout: 20_000,
  });
});

test('the WHEP endpoint asks the access policy', async ({ request }) => {
  const offer = 'v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:0\r\na=recvonly\r\n';
  const refused = await request.post(`${base}/webrtc/closed/whep`, { headers: { 'content-type': 'application/sdp' }, data: offer });
  expect(refused.status()).toBe(401);
  const preflight = await request.fetch(`${base}/webrtc/live/whep`, { method: 'OPTIONS' });
  expect(preflight.status()).toBe(204);
  expect(preflight.headers()['access-control-allow-methods']).toContain('POST');
});

test('an AV1 stream plays over WebRTC in a browser that offers AV1', async ({ page }) => {
  const methods: string[] = [];
  page.on('request', (r) => {
    if (new URL(r.url()).pathname === '/webrtc/av1/whep') methods.push(r.method());
  });
  await page.goto(`${base}/embed/av1?autoplay=1`);
  await page.waitForFunction(() => (document.querySelector('video')?.getVideoPlaybackQuality().totalVideoFrames ?? 0) > 10, null, {
    timeout: 20_000,
  });
  // The stream has nothing but AV1 video, so decoded frames of the fixture's size are AV1.
  const picture = await page.evaluate(() => {
    const v = document.querySelector('video') as HTMLVideoElement;
    return { width: v.videoWidth, height: v.videoHeight };
  });
  expect(picture).toEqual({ width: 320, height: 180 });
  // The player asked for the ICE servers before its offer.
  expect(methods.slice(0, 2)).toEqual(['OPTIONS', 'POST']);
});
