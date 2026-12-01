// Defaults in the forms (task 18.7): the unit of a setting, the "Default: 7 days" hint, what a new
// entry starts with and what "Pin defaults" fills. A small model stands in for the schema reader.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { defaultHint, formatDefault, pinCounts, pinDefaults, prefillDefaults, unitOf } from '../src/lib/defaults.ts';

type N = Record<string, any>;

const defs: Record<string, N> = {
  Entry: {
    type: 'object',
    properties: {
      id: { type: 'string' },
      days: { type: ['integer', 'null'], default: 7 },
      timeout_s: { type: 'integer', default: 5 },
      latency_ms: { type: ['integer', 'null'] },
      tables: { type: 'string', enum: ['both', 'now'], default: 'both' },
      schedule: { type: ['boolean', 'null'], default: true },
      cbr_kbps: { type: ['integer', 'null'] },
      cbr_buffer_ms: { type: ['integer', 'null'], default: 200 },
      gop_s: { type: ['integer', 'null'], default: 2 },
      gop_frames: { type: ['integer', 'null'] },
      extra: { type: 'object', properties: { retries: { type: 'integer', default: 3 } } },
    },
  },
  Out: {
    oneOf: [
      { type: 'object', properties: { type: { const: 'hls' }, segment_s: { type: 'integer', default: 4 }, path: { type: ['string', 'null'] } } },
      { type: 'object', properties: { type: { const: 'udp' }, ttl: { type: 'integer', default: 32 } } },
    ],
  },
  Root: {
    type: 'object',
    properties: {
      settings: { $ref: '#/$defs/Settings' },
      streams: { type: 'array', items: { $ref: '#/$defs/Stream' } },
    },
  },
  Settings: { type: 'object', properties: { flush_ms: { type: 'integer', default: 5 } } },
  Stream: { type: 'object', properties: { id: { type: 'string' }, outputs: { type: 'array', items: { $ref: '#/$defs/Out' } } } },
};

/** The part of the schema reader the defaults use: `$ref`, nullable types, tagged unions, lists. */
const model = {
  resolve(n: N): N {
    return n.$ref ? { ...defs[n.$ref.replace('#/$defs/', '')], ...n, $ref: undefined } : n;
  },
  shape(input: N): any {
    const node = this.resolve(input);
    const type = Array.isArray(node.type) ? node.type.find((t: string) => t !== 'null') : node.type;
    const nullable = Array.isArray(node.type) && node.type.includes('null');
    if (node.enum) return { kind: 'enum', node, nullable };
    if (node.oneOf) {
      const variants = node.oneOf.map((v: N) => ({ tag: v.properties.type.const, node: v }));
      return { kind: 'union', node, nullable, tagKey: 'type', variants };
    }
    if (type === 'array') return { kind: 'array', node, nullable, item: node.items };
    if (type === 'object') return { kind: 'object', node, nullable };
    return { kind: type, node, nullable };
  },
  variant(u: N, tag: string): N | undefined {
    return this.shape(u).variants?.find((v: any) => v.tag === tag)?.node;
  },
};

const entry = model.resolve({ $ref: '#/$defs/Entry' });

test('units come from the end of the name', () => {
  assert.equal(unitOf('timeout_s'), 's');
  assert.equal(unitOf('latency_ms'), 'ms');
  assert.equal(unitOf('days'), 'days');
  assert.equal(unitOf('schedule_days'), 'days');
  assert.equal(unitOf('max_bitrate_kbps'), 'kbit/s');
  assert.equal(unitOf('sync_mbps'), 'Mbit/s');
  assert.equal(unitOf('bandwidth_mhz'), 'MHz');
  assert.equal(unitOf('port'), undefined);
});

test('a default is written with its unit', () => {
  assert.equal(formatDefault('days', 7), '7 days');
  assert.equal(formatDefault('days', 1), '1 day');
  assert.equal(formatDefault('timeout_s', 5), '5 s');
  assert.equal(formatDefault('schedule', true), 'on');
  assert.equal(formatDefault('tables', 'both'), 'both');
  assert.equal(formatDefault('roles', ['api', 'ui']), 'api, ui');
});

test('the hint shows for an empty setting and one that differs, not for the default itself', () => {
  const days = model.shape(entry.properties.days);
  assert.equal(defaultHint(days, 'days', undefined), 'Default: 7 days');
  assert.equal(defaultHint(days, 'days', null), 'Default: 7 days');
  assert.equal(defaultHint(days, 'days', 3), 'Default: 7 days');
  assert.equal(defaultHint(days, 'days', 7), undefined);
  // No default, no hint; an object has none either.
  assert.equal(defaultHint(model.shape(entry.properties.latency_ms), 'latency_ms', undefined), undefined);
  assert.equal(defaultHint(model.shape(entry.properties.extra), 'extra', undefined), undefined);
  assert.equal(defaultHint(model.shape(entry.properties.schedule), 'schedule', undefined), 'Default: on');
});

test('a new entry starts with the defaults of the settings its form shows', () => {
  const made = prefillDefaults(model, entry, 'Entry', {}, { id: 'a' });
  assert.deepEqual(made, { id: 'a', days: 7, timeout_s: 5, tables: 'both', schedule: true, gop_s: 2 });
  // The layout's primary list limits what is written; `cbr_buffer_ms` waits for `cbr_kbps`.
  assert.deepEqual(prefillDefaults(model, entry, 'Entry', { Entry: ['id', 'timeout_s', 'cbr_buffer_ms'] }, { id: 'a' }), { id: 'a', timeout_s: 5 });
  assert.deepEqual(prefillDefaults(model, entry, 'Entry', { Entry: ['timeout_s', 'cbr_buffer_ms'] }, { cbr_kbps: 4000 }), { cbr_kbps: 4000, timeout_s: 5, cbr_buffer_ms: 200 });
  // What the entry already holds stays.
  assert.equal(prefillDefaults(model, entry, 'Entry', {}, { timeout_s: 9 }).timeout_s, 9);
});

test('pinning fills the empty settings, in every entry, and leaves the set ones alone', () => {
  const config: any = {
    streams: [
      { id: 's1', outputs: [{ type: 'hls', id: 'o', segment_s: 6 }, { type: 'udp', id: 'u' }] },
      { id: 's2', outputs: [] },
    ],
  };
  const root = model.resolve({ $ref: '#/$defs/Root' });
  const pinned = pinDefaults(model, root, config, ['settings']);
  assert.deepEqual(config.streams[0].outputs[0], { type: 'hls', id: 'o', segment_s: 6 });
  assert.deepEqual(config.streams[0].outputs[1], { type: 'udp', id: 'u', ttl: 32 });
  // The absent `settings` section is created because the caller asked for it.
  assert.deepEqual(config.settings, { flush_ms: 5 });
  assert.deepEqual(pinCounts(pinned), [
    { section: 'settings', count: 1 },
    { section: 'streams', count: 1 },
  ]);
  assert.equal(pinned.find((p) => p.section === 'streams')?.path, 'streams[0].outputs[1].ttl');
  // Pinned once, nothing is left to pin.
  assert.equal(pinDefaults(model, root, config, ['settings']).length, 0);
});

test('pinning keeps an exclusive pair apart and an explicit empty list', () => {
  const a: any = { gop_frames: 50 };
  pinDefaults(model, entry, a);
  assert.equal(a.gop_s, undefined);
  assert.equal(a.gop_frames, 50);
  const b: any = {};
  pinDefaults(model, entry, b);
  assert.equal(b.gop_s, 2);
  // An absent nested object is not invented.
  assert.equal(b.extra, undefined);
  assert.equal(b.cbr_buffer_ms, undefined);
});
