// SRT bonding: moving the address into the paths and back, and the wording of a path.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  addPath,
  bondingOf,
  clearBonding,
  kbpsText,
  pathStateTone,
  pathStateWord,
  removePath,
  rttText,
  setBonding,
  setPathField,
  usesWeight,
} from '../src/lib/srtbonding.ts';

test('switching bonding on moves host, port and interface into the first path', () => {
  const item: Record<string, unknown> = { mode: 'caller', host: 'a.example', port: 9000, interface: 'eth0', latency_ms: 200 };
  setBonding(item, 'broadcast');
  assert.equal(item.bonding, 'broadcast');
  assert.equal('host' in item, false);
  assert.equal('port' in item, false);
  assert.equal('interface' in item, false);
  assert.deepEqual(item.paths, [{ host: 'a.example', port: 9000, interface: 'eth0' }, { port: 9000 }]);
  assert.equal(item.latency_ms, 200);
});

test('switching off moves the first path back and drops the rest', () => {
  const item: Record<string, unknown> = { mode: 'caller', bonding: 'backup', paths: [{ host: 'a', port: 1, weight: 5 }, { host: 'b', port: 2 }] };
  clearBonding(item);
  assert.equal(bondingOf(item), undefined);
  assert.equal('paths' in item, false);
  assert.deepEqual({ host: item.host, port: item.port }, { host: 'a', port: 1 });
  assert.equal('weight' in item, false);
});

test('an empty item gets two blank paths and survives a round trip', () => {
  const item: Record<string, unknown> = { mode: 'listener' };
  setBonding(item, 'backup');
  assert.deepEqual(item.paths, [{}, {}]);
  clearBonding(item);
  assert.deepEqual(item, { mode: 'listener' });
});

test('changing the mode keeps the paths and drops weights that no longer apply', () => {
  const item: Record<string, unknown> = { mode: 'caller', host: 'a', port: 1 };
  setBonding(item, 'backup');
  (item.paths as Record<string, unknown>[])[0].weight = 10;
  setBonding(item, 'backup');
  assert.equal((item.paths as Record<string, unknown>[])[0].weight, 10);
  setBonding(item, 'broadcast');
  assert.equal((item.paths as Record<string, unknown>[])[0].weight, undefined);
  assert.equal((item.paths as unknown[]).length, 2);
});

test('the weight is for backup on a caller only', () => {
  assert.ok(usesWeight({ mode: 'caller', bonding: 'backup' }));
  assert.ok(!usesWeight({ mode: 'listener', bonding: 'backup' }));
  assert.ok(!usesWeight({ mode: 'caller', bonding: 'broadcast' }));
  assert.ok(!usesWeight({ mode: 'caller' }));
});

test('paths stay between two and eight', () => {
  const item: Record<string, unknown> = { mode: 'caller', host: 'a', port: 1 };
  setBonding(item, 'broadcast');
  removePath(item, 0);
  assert.equal((item.paths as unknown[]).length, 2);
  for (let i = 0; i < 10; i++) addPath(item);
  assert.equal((item.paths as unknown[]).length, 8);
  removePath(item, 3);
  assert.equal((item.paths as unknown[]).length, 7);
});

test('path fields: text, numbers and clearing', () => {
  const p: Record<string, unknown> = {};
  setPathField(p, 'host', ' x.example ');
  setPathField(p, 'port', '9001');
  setPathField(p, 'weight', '0');
  assert.deepEqual(p, { host: 'x.example', port: 9001, weight: 0 });
  setPathField(p, 'host', '');
  setPathField(p, 'port', 'abc');
  assert.deepEqual(p, { weight: 0 });
});

test('live path wording', () => {
  assert.equal(pathStateWord('standby'), 'Standby');
  assert.equal(pathStateTone('active'), 'ok');
  assert.equal(pathStateTone('connecting'), 'warn');
  assert.equal(pathStateTone('broken'), 'bad');
  assert.equal(pathStateTone('down'), 'idle');
  assert.equal(rttText(undefined), '-');
  assert.equal(rttText(12400), '12.4 ms');
  assert.equal(rttText(250000), '250 ms');
  assert.equal(kbpsText(850.2), '850 kbit/s');
  assert.equal(kbpsText(4200), '4.20 Mbit/s');
});
