// The tuner list of the adapter form: who uses a tuner, the card it is on, what an adapter writes
// to name it (device_path with device_index on a multi-tuner card) and the id that follows the
// delivery system and frequency. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  adapterIdBase,
  byCard,
  cardLabel,
  deviceFields,
  deviceState,
  deviceStateText,
  namesDevice,
  recentError,
  type PickDevice,
} from '../src/lib/devicepick.ts';
import { IdFollower, uniqueId } from '../src/lib/ids.ts';

const CARD = '/sys/devices/pci0000:00/0000:00:1c.4/0000:08:00.0';

/** Adapter `n` of an octa card whose adapters are 24..31. */
const octa = (n: number, more: Partial<PickDevice> = {}): PickDevice => ({
  adapter: n,
  frontend: 0,
  name: 'Si2183',
  systems: ['dvbc_annex_a', 'dvbt', 'dvbt2'],
  accessible: true,
  device_path: CARD,
  device_index: n - 24,
  card_adapters: 8,
  ...more,
});

test('who has a tuner', () => {
  assert.equal(deviceState(octa(24), null), 'free');
  assert.equal(deviceStateText(octa(24), null), 'Free');
  assert.equal(deviceState(octa(24, { used_by: 'dvbc-1' }), null), 'used');
  assert.equal(deviceStateText(octa(24, { used_by: 'dvbc-1' }), null), 'Used by dvbc-1');
  assert.equal(deviceState(octa(24, { used_by: 'dvbc-1' }), 'dvbc-1'), 'mine');
  assert.equal(deviceStateText(octa(25, { held_by: ['tvheadend (812)'] }), null), 'In use by tvheadend (812)');
  assert.equal(deviceState(octa(25, { accessible: false }), null), 'denied');
});

test('a tuner of a multi-tuner card is named by the card and its place on it', () => {
  assert.deepEqual(deviceFields(octa(26)), { adapter: 26, device_path: CARD, device_index: 2 });
  assert.equal(cardLabel(octa(26)), 'Card 0000:08:00.0, tuner 3 of 8');
  // A card with one tuner needs no place, a tuner without a card path no card.
  assert.equal(cardLabel({ ...octa(3), card_adapters: 1, device_index: 0 }), null);
  assert.deepEqual(deviceFields({ ...octa(3), device_path: null, device_index: null, frontend: 1 }), { adapter: 3, frontend: 1 });
});

test('which tuner a config names, as the server resolves it', () => {
  const all = [24, 25, 26, 27].map((n) => octa(n));
  const named = (cfg: Parameters<typeof namesDevice>[0]) => all.filter((d) => namesDevice(cfg, d)).map((d) => d.adapter);
  assert.deepEqual(named({ device_path: CARD, device_index: 2 }), [26]);
  // Older configs: the card path with the adapter number, never every tuner of the card.
  assert.deepEqual(named({ device_path: CARD, adapter: 25 }), [25]);
  assert.deepEqual(named({ device_path: CARD }), []);
  assert.deepEqual(named({ adapter: 27 }), [27]);
});

test('tuners are grouped by card in adapter order', () => {
  const single: PickDevice = { adapter: 1, frontend: 0, name: 'USB', systems: ['dvbt2'], accessible: true, device_path: '/sys/usb1', device_index: 0, card_adapters: 1 };
  const groups = byCard([octa(25), single, octa(24)]);
  assert.deepEqual(
    groups.map((g) => [g.card, g.devices.map((d) => d.adapter)]),
    [
      [null, [1]],
      ['0000:08:00.0', [24, 25]],
    ],
  );
});

test('a driver error counts while it is recent', () => {
  const d = octa(24, { last_error: 'tune failed: Input/output error', last_error_ms: 1_000_000 });
  assert.deepEqual(recentError(d, 1_060_000), { message: 'tune failed: Input/output error', ago: 60_000 });
  assert.equal(recentError(d, 1_000_000 + 25 * 3600_000), null);
  assert.equal(recentError(octa(24), 0), null);
});

test('the id of a new adapter follows its system and frequency', () => {
  assert.equal(adapterIdBase({ tune: { system: 'dvbc', frequency_mhz: 346 } }), 'dvbc-346');
  assert.equal(adapterIdBase({ tune: { system: 'dvbt2', frequency_mhz: 474.5 } }), 'dvbt2-474-5');
  assert.equal(adapterIdBase({ tune: { system: 'dvbs2', frequency_mhz: 11778, polarization: 'v' } }), 'dvbs2-11778v');
  assert.equal(adapterIdBase({ tune: { system: 'dvbt2' } }), 'dvbt2');
  assert.equal(adapterIdBase({ type: 'ci' }), 'ci');

  // The form: the id starts as dvbt2-498, follows a switch to DVB-C and a new frequency, and
  // stays once it was typed by hand.
  const taken = ['dvbc-346'];
  let id = uniqueId('dvbt2-498', taken);
  const follower = new IdFollower(id);
  const step = (system: string, f: number) => {
    const next = follower.next(id, undefined, taken, uniqueId(adapterIdBase({ tune: { system, frequency_mhz: f } }), taken));
    if (next !== null) id = next;
  };
  step('dvbc', 346);
  assert.equal(id, 'dvbc-346-2');
  step('dvbc', 354);
  assert.equal(id, 'dvbc-354');
  id = 'cable-a';
  step('dvbc', 362);
  assert.equal(id, 'cable-a');
});
