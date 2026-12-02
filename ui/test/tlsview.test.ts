// Unit test of the TLS settings helpers: `npm run test:unit` (Node runs TypeScript directly).
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  expiryWords,
  hashWithoutToken,
  looksLikePkcs12,
  reconnectUrls,
  secondsLeft,
  splitBind,
  splitDomains,
  toBase64,
  tokenFromHash,
  type ListenerChange,
} from '../src/lib/tlsview.ts';

const change: ListenerChange = {
  token: '0123456789abcdef0123456789abcdef',
  expires_in_ms: 60000,
  expires_at_ms: 1_000_060_000,
  from: '0.0.0.0:8000',
  confirmable_here: false,
  listeners: [
    { bind: '0.0.0.0:8443', tls: true, ui: true, api: true },
    { bind: '192.0.2.5:9000', tls: false, ui: true, api: true },
    { bind: '[::]:8444', tls: true, ui: true, api: false },
    { bind: '0.0.0.0:80', tls: false, ui: false, api: false },
  ],
};

test('reconnect links use the browser host for wildcard binds and carry the token', () => {
  const urls = reconnectUrls(change, { hostname: 'tv.example.com' });
  assert.deepEqual(
    urls.map((u) => u.url),
    [
      'https://tv.example.com:8443/#/settings/tls?listener_confirm=0123456789abcdef0123456789abcdef',
      'http://192.0.2.5:9000/#/settings/tls?listener_confirm=0123456789abcdef0123456789abcdef',
      'https://tv.example.com:8444/#/settings/tls?listener_confirm=0123456789abcdef0123456789abcdef',
    ],
    'the challenge-only listener is no dashboard',
  );
  const v6 = reconnectUrls(change, { hostname: '2001:db8::1' });
  assert.ok(v6[0].url.startsWith('https://[2001:db8::1]:8443/'));
});

test('binds split with and without brackets', () => {
  assert.deepEqual(splitBind('[2001:db8::1]:443'), { host: '2001:db8::1', port: '443' });
  assert.deepEqual(splitBind('127.0.0.1:8000'), { host: '127.0.0.1', port: '8000' });
});

test('the token is read from the hash route and removed from it', () => {
  const hash = '#/settings/tls?listener_confirm=0123456789abcdef&x=1';
  assert.equal(tokenFromHash(hash), '0123456789abcdef');
  assert.equal(hashWithoutToken(hash), '#/settings/tls?x=1');
  assert.equal(hashWithoutToken('#/settings/tls?listener_confirm=0123456789abcdef'), '#/settings/tls');
  assert.equal(tokenFromHash('#/settings/tls'), null);
  assert.equal(tokenFromHash('#/x?listener_confirm=<script>'), null);
});

test('countdown and expiry words', () => {
  assert.equal(secondsLeft(1_000_060_000, 1_000_000_001), 60);
  assert.equal(secondsLeft(1_000_000_000, 1_000_000_500), 0);
  assert.deepEqual(expiryWords(40, 14), { text: '40 days left', tone: 'ok' });
  assert.deepEqual(expiryWords(5, 14), { text: '5 days left', tone: 'warn' });
  assert.deepEqual(expiryWords(1, 14), { text: '1 day left', tone: 'warn' });
  assert.deepEqual(expiryWords(0, 14), { text: 'expires today', tone: 'bad' });
  assert.deepEqual(expiryWords(-3, 14), { text: 'expired 3 days ago', tone: 'bad' });
});

test('files, domains and base64', () => {
  assert.ok(looksLikePkcs12('site.PFX'));
  assert.ok(looksLikePkcs12('a.p12'));
  assert.ok(!looksLikePkcs12('cert.pem'));
  assert.deepEqual(splitDomains('TV.example.com, www.example.com tv.example.com.'), ['tv.example.com', 'www.example.com']);
  assert.equal(toBase64(new TextEncoder().encode('hello')), 'aGVsbG8=');
  const big = new Uint8Array(100_000).fill(65);
  assert.equal(atob(toBase64(big)).length, 100_000);
});
