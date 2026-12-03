// The words of the settings forms (src/lib/form/labels.ts) against the real config schema: every
// option of an enum has a word, and no setting reaches the dashboard under its key, title-cased.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { ENUM_WORDS, FIELD_LABELS, KEY_LABELS, enumWord, fieldLabel, humanise, unitOf } from '../src/lib/form/labels.ts';

type N = Record<string, any>;
const root: N = JSON.parse(readFileSync(join(import.meta.dirname, '..', '..', 'schema', 'gammity.schema.json'), 'utf8'));
const defs: N = root.$defs;
const resolve = (n: N | undefined): N | undefined => {
  while (n?.$ref) n = defs[n.$ref.replace('#/$defs/', '')];
  return n;
};

/** Every value of every string enum of the schema (`enum` or a `oneOf` of constants), and every tag of a tagged union. */
function enumValues(): Map<string, string> {
  const out = new Map<string, string>();
  const visit = (n: unknown, at: string) => {
    if (!n || typeof n !== 'object') return;
    if (Array.isArray(n)) return n.forEach((x) => visit(x, at));
    const node = n as N;
    if (node.type === 'string' && Array.isArray(node.enum)) for (const v of node.enum) out.set(String(v), at);
    if (Array.isArray(node.oneOf) && node.oneOf.length > 0 && node.oneOf.every((o: N) => o.const !== undefined)) {
      for (const o of node.oneOf) out.set(String(o.const), at);
    }
    // The tag of a tagged union (`type: hls`) is shown too: in the header of an entry and in the type chooser.
    if (node.properties?.type?.const !== undefined) out.set(String(node.properties.type.const), at);
    for (const [k, v] of Object.entries(node)) visit(v, `${at}/${k}`);
  };
  visit(root, '');
  return out;
}

test('every option of an enum in the schema has a word', () => {
  const missing = [...enumValues()].filter(([v]) => enumWord('', v) === undefined).map(([v, at]) => `${v} (${at})`);
  assert.deepEqual(missing, [], 'add these values to ENUM_WORDS in form/labels.ts');
});

test('a word is never the raw value, except for names that are their own word', () => {
  // Written as in the standards or as the product names itself.
  const same = new Set(['GET', 'POST', 'PUT', 'newcamd', '1', '2', '4', '1/2', '2/3', '3/4', '5/6', '7/8', '1/3', '1/4', '2/5', '3/5', '4/5', '8/9', '9/10', '1/32', '1/16', '1/8', '1/128', '19/128', '19/256', '0.35', '0.25', '0.20', '1k', '2k', '4k', '8k', '16k', '32k', 'A', 'B', 'C']);
  const raw = Object.entries(ENUM_WORDS).filter(([v, w]) => w === v && !same.has(v));
  assert.deepEqual(raw, []);
});

test('humanise never returns a stored value as it is', () => {
  assert.equal(humanise('top_left'), 'Top left');
  assert.equal(humanise('aes-128'), 'Aes 128');
});

test('a setting of its own can word a value differently', () => {
  assert.equal(enumWord('auth.play.require', 'user'), 'Signed-in users');
  assert.equal(enumWord('auth.play.require', 'none'), 'Anyone');
  assert.equal(enumWord('streams[0].backup.mode', 'active'), 'Automatic, with return');
});

// ---- labels ----

/** Every key of the schema that a person fills in: a single value or a list of values (not an object, a list of objects or a tagged union). */
function leafKeys(): Map<string, string> {
  const out = new Map<string, string>();
  const seen = new Set<string>();
  const scalar = (n: N | undefined): boolean => {
    const x = resolve(n);
    if (!x) return true;
    if (x.properties || (x.additionalProperties && typeof x.additionalProperties === 'object')) return false;
    if (x.oneOf?.some((o: N) => resolve(o)?.properties)) return false;
    if (x.anyOf) return x.anyOf.every(scalar);
    if (x.type === 'array') return scalar(x.items ?? {});
    return true;
  };
  const walk = (n: N | undefined, path: string, depth: number) => {
    const x = resolve(n);
    if (!x || depth > 14) return;
    for (const k of ['anyOf', 'oneOf', 'allOf']) if (Array.isArray(x[k])) for (const y of x[k]) walk(y, path, depth + 1);
    if (x.items) walk(x.items, path, depth + 1);
    if (x.additionalProperties && typeof x.additionalProperties === 'object') walk(x.additionalProperties, path, depth + 1);
    for (const [k, v] of Object.entries<N>(x.properties ?? {})) {
      const p = path ? `${path}.${k}` : k;
      if (seen.has(p)) continue;
      seen.add(p);
      if (scalar(v) && !out.has(k)) out.set(k, p);
      walk(v, p, depth + 1);
    }
  };
  walk(root, '', 0);
  return out;
}

/** Settings whose key is read as it is (a person says "Host" and "Priority"). Everything else needs a label. */
const EVERYDAY = new Set(
  `id name host port url path user password token secret key mode type enabled address interface source priority timeout delay interval size count max min limit level format file dir directory width height offset position color text title label description language languages country region zone group groups role roles index start end from to default method headers header events event template subject body version service provider channel channels stream streams input inputs output outputs audio video image picture track tracks program rate speed buffer queue retries retry cache origin origins domain domains email staging account username frequency bandwidth modulation polarization symbol system pilot tone voltage lnb order pin slot data rtp srt udp http tls cert ca cas cam softcam sap ttl dscp loop pace repeat period cooldown threshold duration packets variants variant window segment segments low latency container encryption rotate bucket database org api codec profile preset crf bitrate gain volume peak target tolerance layout range quality black freeze silence loudness record play publish allow deny backend backends cors embed listeners listener bind acme tags tag categories category include exclude drop keep select visible hold refill redundant stable reload scramble standby share peers transports upstreams peer next previous fingerprint capacity cpu sessions witness preempt keys pssh content signer signing playready widevine policy providers retention client clients session connections ip trusted proxies metrics public playlist ids filter meta preview demand idle rendition pid pids pnr tsid onid lcn nit eit sdt pat pmt tdt tot cat psi time si scope network delivery orbital east west constant guard hierarchy transmission annex fec code lock relock restart filters tune frontend device diseqc committed uncommitted raw repeats unicable scr high lof slof frame fps decode deinterlace crop open gop frames hw gpu gpus processes memory threads nice grace failed fail down up after initial switch settle wait degraded warm on off all last
   days epg link sources services nodes mirrors insert as page stage block join when background padding opacity font standard protocol listen emm expires genre publisher multiplex resize adapter adapters multiplexes transcoders`.split(/\s+/),
);
const UNIT = /_(ms|us|s|kb|mb|gb|kbps|mbps|mhz|khz|db|h|percent|days|lufs|lu|kbd|bps)$/;
/** The labels of FIELD_LABELS apply to a setting by its path inside a form, so a key counts as worded when any path ends in it. */
const worded = new Set(Object.keys(FIELD_LABELS).map((k) => k.split('.').pop()));

test('no setting falls back to its key, title-cased', () => {
  const fallbacks = [...leafKeys()]
    .filter(([key]) => key !== '$schema' && !worded.has(key) && KEY_LABELS[key] === undefined)
    .filter(([key]) => !key.replace(UNIT, '').split('_').every((word) => EVERYDAY.has(word)))
    .map(([key, path]) => `${key} (${path})`);
  assert.deepEqual(fallbacks, [], 'add these to KEY_LABELS (or FIELD_LABELS) in form/labels.ts');
});

test('a label never carries its unit: the field shows it as a suffix', () => {
  const withUnit = Object.entries({ ...FIELD_LABELS, ...KEY_LABELS }).filter(([key, text]) => unitOf(key) !== undefined && / \((s|seconds|ms|µs|kbit\/s|Mbit\/s|KiB|MHz|dB|LUFS|LU|%)\)$/.test(text));
  assert.deepEqual(withUnit, []);
});

test('fieldLabel finds a label by the full path or by the key alone', () => {
  assert.equal(fieldLabel('inputs[1].pnr'), 'Program number');
  assert.equal(fieldLabel('settings.net.dvr_buffer_kb'), 'Hardware buffer');
  assert.equal(fieldLabel('adapters[0].dvr_buffer_kb'), 'Hardware buffer');
});
