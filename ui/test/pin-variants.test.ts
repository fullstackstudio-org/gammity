// "Pin defaults" on the real config schema: a setting is only pinned where it is valid for the
// object it is in (an EPG source of type xmltv takes no `days`). The Rust side checks the same
// against the validator (crates/gammity-config/tests/pin_defaults.rs); this file checks the
// dashboard's own pinning: every example config, and sources of every type.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { pinDefaults } from '../src/lib/defaults.ts';

type N = Record<string, any>;

const root: N = JSON.parse(readFileSync(join(import.meta.dirname, '..', '..', 'schema', 'gammity.schema.json'), 'utf8'));
const defs: N = root.$defs;
const SPECIAL = new Set(['Secret', 'PidSelector', 'RtpMode', 'UnicablePosition', 'HlsVariant', 'Subtitles', 'TsSubtitles', 'Require2fa']);

/** The part of the schema reader the defaults use (lib/schema.ts, without the page-side imports). */
const model = {
  resolve(n: N): { node: N; ref?: string } {
    if (!n.$ref) return { node: n };
    const name = n.$ref.replace('#/$defs/', '');
    const { $ref: _r, ...own } = n;
    return { node: { ...defs[name], ...own }, ref: name };
  },
  shape(input: N): any {
    let { node, ref } = this.resolve(input);
    let nullable = false;
    if (node.anyOf) {
      const rest = node.anyOf.filter((x: N) => x.type !== 'null');
      if (rest.length !== node.anyOf.length && rest.length === 1) {
        nullable = true;
        const inner = this.resolve(rest[0]);
        node = { ...inner.node, description: node.description ?? inner.node.description, default: node.default ?? inner.node.default };
        ref = inner.ref;
      }
    }
    if (Array.isArray(node.type)) {
      const rest = node.type.filter((t: string) => t !== 'null');
      nullable = nullable || rest.length !== node.type.length;
      node = { ...node, type: rest.length === 1 ? rest[0] : rest };
    }
    if (ref && SPECIAL.has(ref)) return { kind: 'special', node, ref, nullable };
    if (node.enum) return { kind: 'enum', node, ref, nullable };
    if (node.oneOf) {
      if (node.oneOf.every((x: N) => x.const !== undefined)) return { kind: 'enum', node, ref, nullable };
      const tagged = node.oneOf.map((x: N) => this.resolve(x).node);
      const tagKey = ['type', 'system'].find((k) => tagged.every((x: N) => x.properties?.[k]?.const !== undefined));
      if (tagKey) {
        return { kind: 'union', node, ref, nullable, tagKey, variants: tagged.map((x: N) => ({ tag: String(x.properties[tagKey].const), node: x })) };
      }
    }
    if (node.anyOf) return { kind: 'any', node, ref, nullable };
    switch (node.type) {
      case 'array':
        return { kind: 'array', node, ref, nullable, item: node.items ?? {} };
      case 'object':
        if (node.properties) return { kind: 'object', node, ref, nullable };
        if (node.additionalProperties && typeof node.additionalProperties === 'object') return { kind: 'map', node, ref, nullable, item: node.additionalProperties };
        return { kind: 'any', node, ref, nullable };
      default:
        return { kind: node.type, node, ref, nullable };
    }
  },
  variant(): undefined {
    return undefined;
  },
};

const sections = Object.entries(root.properties as N)
  .filter(([, n]) => {
    const s = model.shape(n);
    return s.kind === 'object' && !s.nullable;
  })
  .map(([k]) => k);

const pin = (config: unknown) => pinDefaults(model, root, config, sections);

/** Every `x-applies-when` of the schema that a pinned setting breaks, walking the pinned config. */
function violations(config: N): string[] {
  const out: string[] = [];
  const walk = (n: N, v: any, path: string) => {
    const shape = model.shape(n);
    if (shape.kind === 'array') return Array.isArray(v) && v.forEach((x, i) => walk(shape.item, x, `${path}[${i}]`));
    if (shape.kind === 'map') return v && typeof v === 'object' && Object.entries(v).forEach(([k, x]) => walk(shape.item, x, `${path}.${k}`));
    if (!['object', 'union'].includes(shape.kind) || !v || typeof v !== 'object' || Array.isArray(v)) return;
    const props: N | undefined = shape.kind === 'union' ? shape.variants.find((x: N) => x.tag === v[shape.tagKey])?.node.properties : shape.node.properties;
    if (!props) return;
    for (const [k, child] of Object.entries<N>(props)) {
      const here = path === '' ? k : `${path}.${k}`;
      const when = child['x-applies-when'] as Record<string, string[]> | undefined;
      if (when && v[k] !== undefined && v[k] !== null) {
        for (const [tag, values] of Object.entries(when)) {
          const cur = v[tag] ?? model.shape(props[tag] ?? {}).node.default;
          const ok = values.includes('*') ? v[tag] !== undefined && v[tag] !== null && v[tag] !== '' : values.includes(String(cur));
          if (!ok) out.push(`${here} is only for ${tag} in [${values}] but ${tag} is ${cur}`);
        }
      }
      if (v[k] !== undefined) walk(child, v[k], here);
    }
  };
  walk(root, config, '');
  return out;
}

test('an EPG source is pinned with what is valid for its type', () => {
  const config: N = {
    epg: {
      sources: [
        { id: 'a', url: 'https://example.com/g.xml' },
        { id: 'b', type: 'xmltv', path: '/g.xml' },
        { id: 'c', type: 'eit', stream: 's' },
        { id: 'd', type: 'eit', adapter: 'ad' },
      ],
    },
  };
  const pinned = pin(config);
  const [a, b, c, d] = config.epg.sources;
  for (const x of [a, b]) {
    assert.equal(x.refresh_s, 21600);
    assert.equal(x.timeout_s, 60);
    for (const key of ['schedule', 'days', 'tables', 'services', 'stream', 'adapter', 'input']) assert.equal(x[key], undefined, `${key} on xmltv ${x.id}`);
  }
  for (const x of [c, d]) {
    assert.equal(x.schedule, true);
    assert.equal(x.days, 7);
    assert.equal(x.tables, 'both');
    for (const key of ['refresh_s', 'timeout_s', 'url', 'path', 'timezone']) assert.equal(x[key], undefined, `${key} on eit ${x.id}`);
  }
  assert.ok(!pinned.some((p) => /^epg\.sources\[[01]\]\.(schedule|days|tables)$/.test(p.path)));
  assert.deepEqual(violations(config), []);
});

test('an inline link input gets the publisher default, one with upstreams does not', () => {
  const config: N = {
    streams: [
      { id: 's', inputs: [{ id: 'i', type: 'gammity', url: 'https://x/y', peer: 'p', key: 'k', stream: 'z' }, { id: 'j', type: 'gammity', from: ['u'], stream: 'z' }], outputs: [] },
    ],
  };
  pin(config);
  assert.equal(config.streams[0].inputs[0].publisher, 'inline');
  assert.equal(config.streams[0].inputs[1].publisher, undefined);
  assert.equal(config.streams[0].inputs[1].allow_plaintext, undefined);
});

test('a burn-in gets the defaults of its own type', () => {
  const config: N = {
    streams: [{ id: 's', inputs: [], outputs: [], transcode: { burn: [{ type: 'text', text: 'hi' }, { type: 'time' }, { type: 'subtitles' }] } }],
  };
  pin(config);
  const [text, time, subs] = config.streams[0].transcode.burn;
  assert.equal(text.format, undefined);
  assert.equal(text.track, undefined);
  assert.equal(time.format, '%H:%M:%S');
  assert.equal(time.track, undefined);
  assert.equal(subs.track, 'auto');
  assert.equal(subs.format, undefined);
});

test('pinning the example configs never writes a setting where it does not apply', () => {
  const dir = join(import.meta.dirname, '..', '..', 'examples');
  const files = readdirSync(dir).filter((f) => f.endsWith('.json'));
  assert.ok(files.length >= 10);
  let total = 0;
  for (const f of files) {
    const config = JSON.parse(readFileSync(join(dir, f), 'utf8'));
    total += pin(config).length;
    assert.deepEqual(violations(config), [], f);
  }
  assert.ok(total > 100);
});

test('pinning twice writes nothing the second time', () => {
  const dir = join(import.meta.dirname, '..', '..', 'examples');
  const config = JSON.parse(readFileSync(join(dir, 'full.json'), 'utf8'));
  pin(config);
  assert.equal(pin(config).length, 0);
});

test('Pin all writes settings.update.api, also when the file has no settings section', () => {
  const config: N = { version: 1, streams: [{ id: 's', inputs: [], outputs: [] }] };
  const pinned = pin(config);
  assert.ok(pinned.some((p) => p.path === 'settings.update.api'));
  assert.equal(config.settings.update.api, true);
  // The sections of a stream are not created by pinning the config.
  assert.equal(config.streams[0].backup, undefined);
  assert.equal(config.streams[0].processing, undefined);
  // Pinning one stream on its own does not create its sections either.
  const stream: N = { id: 't', inputs: [], outputs: [] };
  pinDefaults(model, defs.Stream, stream);
  assert.equal(stream.processing, undefined);
});

test('nothing is pinned in a setting that follows another layer', () => {
  const config: N = {
    settings: { quality: { black: { threshold: 0.2 } } },
    transcode_profiles: [{ id: 'p', audio: { codec: 'mp2' } }],
    transcoders: [
      {
        id: 't',
        source: 's',
        profile: 'p',
        audio: { bitrate_kbps: 192, loudness: { true_peak_db: -2 } },
        audio_tracks: [{ language: 'eng', audio: { codec: 'aac' } }],
        renditions: [{ id: 'r', video: 'copy', audio: { sample_rate: 48000 } }],
      },
    ],
    streams: [
      {
        id: 's',
        inputs: [],
        outputs: [],
        quality: { black: { threshold: 0.1 } },
        backup: { down_after_s: 3 },
        epg: { source: 'x', channel: 'c' },
      },
    ],
  };
  const pinned = pin(config);
  for (const p of pinned) {
    assert.ok(!/^streams\[\d+\]\.(quality|backup|epg)\./.test(p.path), p.path);
    assert.ok(!/\.audio(\.|_tracks)/.test(p.path), p.path);
    assert.ok(!/^transcoders\[0\]\.(hw|device|decode|deinterlace|gop_s|on_full|subtitles|data)$/.test(p.path), `${p.path}: a transcoder with a profile takes it from the profile`);
  }
  // The global layer itself is pinned.
  assert.ok(pinned.some((p) => p.path === 'settings.quality.keyframe_interval_s'));
  assert.deepEqual(config.streams[0].quality, { black: { threshold: 0.1 } });
  assert.deepEqual(config.transcoders[0].renditions[0].audio, { sample_rate: 48000 });
});
