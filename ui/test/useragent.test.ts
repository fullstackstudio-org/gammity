import assert from 'node:assert/strict';
import { test } from 'node:test';
import { parseUserAgent as p } from '../src/lib/useragent.ts';

const cases: [string, string][] = [
  ['Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36', 'Chrome on macOS'],
  ['Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36 Edg/120.0.0.0', 'Edge on Windows'],
  ['Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:121.0) Gecko/20100101 Firefox/121.0', 'Firefox on Windows'],
  ['Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Safari/605.1.15', 'Safari on macOS'],
  ['Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1', 'Safari on iOS'],
  ['Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36', 'Chrome on Android'],
  ['VLC/3.0.20 LibVLC/3.0.20', 'VLC 3.0'],
  ['Lavf/60.3.100', 'ffmpeg'],
  ['ExoPlayer/2.18', 'ExoPlayer'],
  ['Kodi/20.2 (Linux; Android 11) Android/11 Sys_CPU/aarch64', 'Kodi 20.2'],
  ['GStreamer souphttpsrc libsoup/3.0', 'GStreamer'],
  ['curl/8.4.0', 'curl'],
  ['Flussonic/23.12', 'Flussonic'],
  ['Mozilla/5.0 (X11; Linux armv7l) AppleWebKit/537.36 MAG322 stb', 'Set-top box (MAG322)'],
  ['Mozilla/5.0 (SMART-TV; Linux; Tizen 6.0) AppleWebKit/537.36', 'Set-top box (Tizen)'],
  ['hls.js Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Chrome/120.0.0.0 Safari/537.36', 'hls.js in Chrome'],
  ['MyPlayer/1.2.3 (x)', 'MyPlayer 1.2'],
  ['', ''],
];
for (const [ua, want] of cases) test(`user agent: ${want || 'empty'}`, () => assert.equal(p(ua), want));
