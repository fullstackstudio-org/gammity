// The address handling of the embeddable player (ui/embed/src/params.ts): what is read from the
// page's own query, which parameters go on to the media requests and the archive start time.
// Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { clock, forwarded, iceServers, parseConfig, parseFrom, playlistUrl, refusal, type Config } from '../embed/src/params.ts';

const NOW = Date.UTC(2026, 11, 1, 12, 0, 0);
const config: Config = { stream: 'tv1', hls: '/hls/tv1/index.m3u8', low_latency: false, dvr: '/dvr/tv1', whep: null };

test('the config is read and refused when it is not an object with a stream', () => {
  assert.deepEqual(parseConfig(JSON.stringify(config)), config);
  assert.equal(parseConfig(undefined), null);
  assert.equal(parseConfig('not json'), null);
  assert.equal(parseConfig('{"hls":"/x"}'), null);
  assert.deepEqual(parseConfig('{"stream":"a","hls":5,"dvr":null}'), { stream: 'a', hls: null, low_latency: false, dvr: null, whep: null });
});

test('only token, tracks and alang go on to the media requests', () => {
  assert.equal(forwarded(''), '');
  assert.equal(forwarded('?autoplay=1&mode=realtime&from=5'), '');
  assert.equal(forwarded('?token=abc&tracks=a2v1&alang=nld&autoplay=1'), '?token=abc&tracks=a2v1&alang=nld');
  assert.equal(forwarded('?tracks=a2%2Cv1'), '?tracks=a2%2Cv1');
});

test('from takes Unix seconds, seconds ago and ISO times, never the future', () => {
  const now = Math.floor(NOW / 1000);
  assert.equal(parseFrom('1764590000', NOW), 1764590000);
  assert.equal(parseFrom('-300', NOW), now - 300);
  assert.equal(parseFrom('2026-12-01T10:00:00Z', NOW), Date.UTC(2026, 11, 1, 10) / 1000);
  assert.equal(parseFrom(String(now + 100), NOW), null);
  assert.equal(parseFrom('2026-12-01T13:00:00Z', NOW), null);
  assert.equal(parseFrom('yesterday', NOW), null);
  assert.equal(parseFrom('12', NOW), null);
  assert.equal(parseFrom(null, NOW), null);
  assert.equal(parseFrom('', NOW), null);
});

test('the playlist is the live one, or the archive from a moment, with the token kept', () => {
  assert.deepEqual(playlistUrl(config, '', NOW), { url: '/hls/tv1/index.m3u8', dvr: false });
  assert.deepEqual(playlistUrl(config, '?token=t&tracks=a2', NOW), { url: '/hls/tv1/index.m3u8?token=t&tracks=a2', dvr: false });
  assert.deepEqual(playlistUrl(config, '?from=1764590000&token=t', NOW), { url: '/dvr/tv1/index-1764590000-now.m3u8?token=t', dvr: true });
  assert.ok('error' in playlistUrl({ ...config, dvr: null }, '?from=1764590000', NOW));
  assert.ok('error' in playlistUrl(config, '?from=soon', NOW));
  assert.ok('error' in playlistUrl({ ...config, hls: null }, '', NOW));
  // A stream that only records still plays from the archive.
  assert.deepEqual(playlistUrl({ ...config, hls: null }, '?from=-60', NOW), { url: `/dvr/tv1/index-${Math.floor(NOW / 1000) - 60}-now.m3u8`, dvr: true });
});

test('clock and refusal texts', () => {
  assert.equal(clock(0), '0:00');
  assert.equal(clock(75.9), '1:15');
  assert.equal(clock(3725), '1:02:05');
  assert.equal(clock(-5), '0:00');
  assert.match(refusal(401), /token/);
  assert.match(refusal(403), /token/);
  assert.match(refusal(404), /not available/);
  assert.match(refusal(undefined), /could not be played/);
});

test('ICE servers from the Link headers of a WHEP endpoint', () => {
  assert.match(refusal(422), /video/);
  assert.deepEqual(iceServers(null), []);
  const header =
    '<stun:stun.example.net>; rel="ice-server", ' +
    '<turn:turn.example.net:3478?transport=udp>; rel="ice-server"; username="1003600:alice"; credential="a\\"b,c"; credential-type="password", ' +
    '</other>; rel="next", <https://example.net/x>; rel="ice-server"';
  assert.deepEqual(iceServers(header), [
    { urls: 'stun:stun.example.net' },
    { urls: 'turn:turn.example.net:3478?transport=udp', username: '1003600:alice', credential: 'a"b,c' },
  ]);
});
