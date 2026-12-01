// The decisions behind the Optimize page: the summary line, the order of the checks and which words
// of a fix are web addresses. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { attention, inCategory, linkify, overall, showsRecommended, summaryLine } from '../src/lib/optimize.ts';

const summary = (ok: number, warn: number, fail: number, info = 0, unknown = 0) => ({ ok, warn, fail, info, unknown });

const check = (id: string, category: string, status: string, extra: object = {}) =>
  ({ id, category, status, title: id, current: 'x', detail: '', ...extra }) as never;

test('the summary line counts ok, warnings and problems with the right nouns', () => {
  assert.equal(summaryLine(summary(12, 3, 1)), '12 ok, 3 warnings, 1 problem');
  assert.equal(summaryLine(summary(0, 1, 2)), '0 ok, 1 warning, 2 problems');
  assert.equal(summaryLine(summary(5, 0, 0)), '5 ok, 0 warnings, 0 problems');
});

test('notes and checks that could not run come after the three counts', () => {
  assert.equal(summaryLine(summary(5, 1, 0, 4, 2)), '5 ok, 1 warning, 0 problems (4 notes, 2 not checked)');
  assert.equal(summaryLine(summary(5, 1, 0, 1, 0)), '5 ok, 1 warning, 0 problems (1 note)');
});

test('the overall state is the worst one', () => {
  assert.equal(overall(summary(9, 0, 0, 3, 3)), 'ok');
  assert.equal(overall(summary(9, 2, 0)), 'warn');
  assert.equal(overall(summary(9, 2, 1)), 'fail');
});

test('a category lists problems first, then warnings, notes, unchecked and fine rows, each in server order', () => {
  const checks = [
    check('a', 'network', 'ok'),
    check('b', 'network', 'warn'),
    check('x', 'system', 'fail'),
    check('c', 'network', 'fail'),
    check('d', 'network', 'unknown'),
    check('e', 'network', 'info'),
    check('f', 'network', 'warn'),
    check('g', 'network', 'ok'),
  ];
  assert.deepEqual(
    inCategory(checks, 'network').map((c) => c.id),
    ['c', 'b', 'f', 'e', 'd', 'a', 'g'],
  );
  assert.deepEqual(
    inCategory(checks, 'system').map((c) => c.id),
    ['x'],
  );
  assert.deepEqual(inCategory(checks, 'dvb'), []);
});

test('only problems and warnings count as needing attention', () => {
  const checks = [check('a', 'gpu', 'ok'), check('b', 'gpu', 'warn'), check('c', 'gpu', 'fail'), check('d', 'gpu', 'info'), check('e', 'gpu', 'unknown'), check('f', 'dvb', 'fail')];
  assert.equal(attention(checks, 'gpu'), 2);
  assert.equal(attention(checks, 'dvb'), 1);
  assert.equal(attention(checks, 'network'), 0);
});

test('web addresses in a fix text become links, nothing else does', () => {
  assert.deepEqual(linkify('plain text'), [{ text: 'plain text' }]);
  assert.deepEqual(linkify(''), []);
  assert.deepEqual(linkify('See https://github.com/keylase/nvidia-patch for it.'), [
    { text: 'See ' },
    { text: 'https://github.com/keylase/nvidia-patch', href: 'https://github.com/keylase/nvidia-patch' },
    { text: ' for it.' },
  ]);
  // Trailing punctuation and brackets stay outside the address.
  assert.deepEqual(linkify('(https://example.com/a.b).'), [
    { text: '(' },
    { text: 'https://example.com/a.b', href: 'https://example.com/a.b' },
    { text: ').' },
  ]);
  // Two addresses.
  assert.equal(linkify('https://a.example and https://b.example').filter((p) => p.href).length, 2);
  // Other schemes are never links.
  assert.deepEqual(linkify('javascript:alert(1) ftp://x.example'), [{ text: 'javascript:alert(1) ftp://x.example' }]);
});

test('the recommended value is shown when the check could be read', () => {
  assert.equal(showsRecommended(check('a', 'gpu', 'warn', { recommended: '64 MiB' })), true);
  assert.equal(showsRecommended(check('a', 'gpu', 'warn')), false);
  assert.equal(showsRecommended(check('a', 'gpu', 'unknown', { recommended: '64 MiB' })), false);
});
