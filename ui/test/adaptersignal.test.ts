import assert from 'node:assert/strict';
import { test } from 'node:test';
import { adapterTitle, deviceModel, isTuneName, systemChips, uncSum, counterSaturated, nextTrend, uncRate, uncTotalNote } from '../src/lib/adaptersignal.ts';

test('uncorrected blocks are a rate: the server interval wins, else the step of the counter', () => {
  assert.equal(uncRate({ unc: 3, unc_total: 65535 }, 65535), 3);
  assert.equal(uncRate({ unc: 0, unc_total: 65535 }, null), 0);
  assert.equal(uncRate({ unc_total: 110 }, 100), 10);
  assert.equal(uncRate({ unc_total: 65535 }, 65535), 0);
  assert.equal(uncRate({ unc_total: 5 }, 65535), 0, 'a wrapped or reset counter is no burst');
  assert.equal(uncRate({ unc_total: 5 }, null), null);
  assert.equal(uncRate(null, 1), null);
});

test('the trend keeps the last bit rates and the previous counter', () => {
  let t = nextTrend(undefined, { unc_total: 10 }, 100, 3);
  t = nextTrend(t, { unc_total: 14 }, 200, 3);
  t = nextTrend(t, { unc_total: 14 }, 300, 3);
  t = nextTrend(t, { unc_total: 14 }, 400, 3);
  assert.deepEqual(t.bps, [200, 300, 400]);
  assert.equal(t.uncRate, 0);
  assert.equal(t.uncPrev, 14);
  assert.equal(nextTrend(t, { unc_total: 20 }, null, 3).uncRate, 6);
});

test('a full 16-bit counter is explained, not shown as an alarm', () => {
  assert.equal(counterSaturated(65535), true);
  assert.equal(counterSaturated(12), false);
  assert.match(uncTotalNote(65535) ?? '', /counter is full/);
  assert.equal(uncTotalNote(null), undefined);
});

test('an adapter without a name is called after its tuning', () => {
  assert.equal(adapterTitle('Roof', ['DVB-C', '290 MHz'], 'c14'), 'Roof');
  assert.equal(adapterTitle(null, ['DVB-C', '290 MHz', '6900 kS/s'], 'c14'), 'DVB-C 290 MHz');
  assert.equal(adapterTitle(null, [], 'c14'), 'c14');
});

test('a name that only restates a tuning is stale after a retune: the live tuning is the title', () => {
  assert.equal(isTuneName('290 MHz'), true);
  assert.equal(isTuneName('DVB-C 290 MHz'), true);
  assert.equal(isTuneName('11778 V 27500'), true);
  assert.equal(isTuneName('Roof dish'), false);
  assert.equal(isTuneName('Kabel 290'), false);
  assert.equal(adapterTitle('290 MHz', ['DVB-C', '362 MHz', '6900 kS/s'], 'c14'), 'DVB-C 362 MHz');
});

test('errors are summed over the history, and a tuner is named by model and systems', () => {
  assert.equal(uncSum([{ unc: 2 }, { unc: null }, { unc: 3 }]), 5);
  assert.equal(uncSum([{}, {}]), null);
  assert.equal(deviceModel('Turbosight TBS 6209 (Octa DVB-T/T2/C/C2/ISDB-T)'), 'TBS 6209');
  assert.equal(deviceModel('Demo DVB-T2 tuner'), 'Demo DVB-T2 tuner');
  assert.deepEqual(systemChips(['dvbt', 'dvbt2', 'dvbc_annex_a', 'dvbc_annex_c']), ['T', 'T2', 'C', 'C (C)']);
});
