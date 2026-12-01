// Starts a real `gammity run` with encrypting DASH and HLS-fMP4 outputs and a small static
// server for the player page. Playwright runs this as its web server; `/ready` answers 200
// once every manifest and playlist can be played.
//
// - The source is a 60 s H.264/AAC clip made here with ffmpeg (testsrc2 + a sine tone), played
//   in a loop by a `file` input.
// - Stream `plain`: DASH with `cenc` and HLS-fMP4 with `cbcs`, one key. Stream `rot`: the same
//   with two keys and `rotate_s: 4` (a new key every 4 s of media).
// - The ClearKey test endpoint is on (loopback only). The keys below are test keys.
// - The page and Shaka Player (from node_modules, no CDN) are served on port + 1.

import { spawn, spawnSync } from 'node:child_process';
import { createReadStream, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const run = join(here, '.run');
const port = Number(process.env.GAMMITY_DRM_PORT ?? 18090);

export const KEYS = [
  { key_id: '0123456789abcdef0123456789abcdef', key: '00112233445566778899aabbccddeeff' },
  { key_id: 'fedcba9876543210fedcba9876543210', key: 'ffeeddccbbaa99887766554433221100' },
];

const build = spawnSync('cargo', ['build', '-p', 'gammity'], { cwd: root, stdio: 'inherit' });
if (build.status !== 0) process.exit(build.status ?? 1);
const target = process.env.CARGO_TARGET_DIR ?? join(root, 'target');
const bin = join(target, 'debug', 'gammity');

rmSync(run, { recursive: true, force: true });
mkdirSync(run, { recursive: true });
const source = join(run, 'source.ts');
const made = spawnSync(
  'ffmpeg',
  [
    '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=25', '-f', 'lavfi',
    '-i', 'sine=frequency=440:sample_rate=48000', '-t', '60', '-c:v', 'libx264',
    '-preset', 'veryfast', '-profile:v', 'main', '-g', '50', '-keyint_min', '50',
    '-sc_threshold', '0', '-bf', '2', '-b:v', '800k', '-pix_fmt', 'yuv420p', '-c:a', 'aac',
    '-b:a', '64k', '-f', 'mpegts', '-y', source,
  ],
  { stdio: 'inherit' },
);
if (made.status !== 0) process.exit(made.status ?? 1);

const outputs = (rotate_s) => [
  { type: 'dash', id: 'dash', segment_s: 2, window: 10, drm: { provider: 'test', rotate_s } },
  {
    type: 'hls', id: 'hls', container: 'fmp4', segment_s: 2, window: 10,
    drm: { provider: 'test', scheme: 'cbcs', rotate_s },
  },
];
const stream = (id, rotate_s) => ({
  id,
  inputs: [{ type: 'file', id: 'f', path: source }],
  outputs: outputs(rotate_s),
});
const config = {
  version: 1,
  http: { listeners: [{ bind: `127.0.0.1:${port}` }] },
  settings: { data_dir: join(run, 'data'), clearkey_licence: {} },
  drm: { providers: [{ id: 'test', type: 'static', keys: KEYS }] },
  streams: [stream('plain', 0), stream('rot', 4)],
};
const file = join(run, 'config.json');
writeFileSync(file, JSON.stringify(config, null, 2));
const child = spawn(bin, ['run', '-c', file], { cwd: run, stdio: 'inherit' });

const manifests = ['/dash/plain/manifest.mpd', '/hls/plain/index.m3u8', '/dash/rot/manifest.mpd', '/hls/rot/index.m3u8'];
const shaka = join(here, 'node_modules', 'shaka-player', 'dist', 'shaka-player.compiled.js');
const server = createServer(async (req, res) => {
  if (req.url === '/ready') {
    const states = await Promise.all(
      manifests.map((m) => fetch(`http://127.0.0.1:${port}${m}`).then((r) => r.status).catch(() => 0)),
    );
    res.writeHead(states.every((s) => s === 200) ? 200 : 503).end(states.join(' '));
    return;
  }
  const files = { '/': ['page.html', 'text/html'], '/shaka.js': [shaka, 'text/javascript'], '/shaka-debug.js': [shaka.replace('compiled.js', 'compiled.debug.js'), 'text/javascript'] };
  const hit = files[req.url.split('?')[0]];
  if (!hit) {
    res.writeHead(404).end();
    return;
  }
  res.writeHead(200, { 'content-type': hit[1] });
  createReadStream(hit[0].startsWith('/') ? hit[0] : join(here, hit[0])).pipe(res);
});
server.listen(port + 1, '127.0.0.1');

const stop = () => {
  child.kill('SIGTERM');
  server.close();
};
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
child.on('exit', (code) => {
  server.close();
  process.exit(code ?? 0);
});
