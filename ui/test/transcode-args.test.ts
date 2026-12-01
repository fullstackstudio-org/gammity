// The editors' checks of encoder options and custom ffmpeg arguments, and the copy rules of a
// ladder. They mirror crates/gammity-config/src/validate/transcode.rs; the first test keeps the
// deny list in step with the Rust source. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  ENCODER_OPTION_DENY,
  EXTRA_ARG_DENY,
  encoderOptionProblems,
  extraArgProblems,
  fromRows,
  isOption,
  rowProblems,
  toRows,
} from '../src/lib/transcode/args.ts';
import { audioMode, copiesEverything, copyHint } from '../src/lib/transcode/copy.ts';

const rust = readFileSync(join(fileURLToPath(new URL('.', import.meta.url)), '..', '..', 'crates/gammity-config/src/validate/transcode.rs'), 'utf8');

/** The body of a `const NAME: ...` table of the Rust source, comments dropped. */
function rustBody(name: string): string {
  const start = rust.indexOf(`const ${name}:`);
  assert.ok(start >= 0, `${name} not found in the Rust source`);
  const end = rust.indexOf('\n];', start);
  return rust
    .slice(start, end)
    .split('\n')
    .filter((l) => !l.trim().startsWith('//'))
    .join('\n');
}

/** The first column of a table of `("name", "why")` pairs, as rustfmt may wrap them. */
const rustPairs = (name: string) => [...rustBody(name).matchAll(/\(\s*"([^"]+)",\s*"/g)].map((m) => m[1]);
/** The items of a list of one `"name",` per line. */
const rustList = (name: string) => [...rustBody(name).matchAll(/^\s*"([^"]+)",\s*$/gm)].map((m) => m[1]);

test('the deny lists are the ones of the server', () => {
  assert.deepEqual(new Set(rustPairs('EXTRA_ARG_DENY')), new Set(Object.keys(EXTRA_ARG_DENY)));
  assert.deepEqual(new Set(rustList('ENCODER_OPTION_DENY')), ENCODER_OPTION_DENY);
});

test('an option is a dash and a letter; a negative number is a value', () => {
  assert.equal(isOption('-bf'), true);
  assert.equal(isOption('-x264-params'), true);
  assert.equal(isOption('-1'), false);
  assert.equal(isOption('-0.5'), false);
  assert.equal(isOption('-.5'), false);
  assert.equal(isOption('-'), false);
  assert.equal(isOption('0'), false);
});

test('encoder overrides are accepted', () => {
  for (const args of [['-bf', '0'], ['-tune', 'zerolatency'], ['-x264-params', 'keyint=50:bframes=0'], ['-qmin', '-1', '-strict', 'experimental'], ['-flags', '+cgop'], []]) {
    assert.deepEqual(extraArgProblems(args), [], args.join(' '));
  }
});

test('every denied class is refused and names the argument', () => {
  for (const name of ['i', 'f', 'y', 'n', 'map', 'filter_complex', 'lavfi', 'filter_script', 'vf', 'af', 'filter', 'reinit_filter', 'progress', 'report', 'stats', 'stats_period', 'dump', 'dump_attachment', 'attach', 'copyts', 'start_at_zero', 'protocol_whitelist', 'c', 'metadata', 'shortest', 'ss', 'an', 'hwaccel', 'mpegts_flags']) {
    const found = extraArgProblems([`-${name}`, '1']);
    assert.ok(found.some((p) => p.index === 0 && p.message.includes('not allowed')), name);
  }
  const found = extraArgProblems(['-bf', '0', '-vf', 'scale=1:1']);
  assert.equal(found[0].index, 2);
  assert.match(found[0].message, /"-vf" is not allowed/);
});

test('paths, URLs and files are refused', () => {
  for (const bad of ['http://example.invalid/x', '/etc/passwd', 'dir/file', '../x', '.hidden', '@list', 'file:out.txt', 'pipe:1', 'unix:sock']) {
    assert.ok(extraArgProblems(['-tune', bad]).some((p) => p.index === 1), bad);
  }
  assert.match(extraArgProblems(['-x264-params', 'stats=run.log:bframes=0'])[0].message, /inside the parameter list/);
  assert.match(extraArgProblems(['-x265-params', 'pass=2'])[0].message, /inside the parameter list/);
});

test('shape and limits', () => {
  assert.match(extraArgProblems(['0'])[0].message, /value without an option/);
  assert.match(extraArgProblems(['-bf', '0', '1'])[0].message, /at most one value/);
  assert.match(extraArgProblems(['-bf:v', '0'])[0].message, /plain option name/);
  assert.match(extraArgProblems(['--bf', '0'])[0].message, /plain option name/);
  assert.match(extraArgProblems(['-tune', 'café'])[0].message, /printable ASCII/);
  assert.match(extraArgProblems(['-tune', ''])[0].message, /1 to 256 bytes/);
  assert.match(extraArgProblems(['-tune', 'a'.repeat(257)])[0].message, /1 to 256 bytes/);
  assert.deepEqual(extraArgProblems(['-tune', 'a'.repeat(256)]), []);
  const many = Array.from({ length: 33 }, (_, n) => `-o${n}`);
  assert.equal(extraArgProblems(many)[0].index, -1);
  assert.deepEqual(extraArgProblems(many.slice(0, 32)), []);
});

test('encoder options follow the key and value patterns', () => {
  assert.deepEqual(encoderOptionProblems('tune', 'zerolatency'), []);
  assert.deepEqual(encoderOptionProblems('aq-mode', '3'), []);
  assert.match(encoderOptionProblems('AQ', '3')[0], /lowercase/);
  assert.match(encoderOptionProblems('x264-params', 'a=b')[0], /not allowed/);
  assert.match(encoderOptionProblems('tune', '/etc/passwd')[0], /Values are/);
  assert.match(encoderOptionProblems('tune', '')[0], /Values are/);
});

test('the editor rows round trip and put problems at their cell', () => {
  const args = ['-bf', '0', '-flags', '+cgop', '-strict'];
  const rows = toRows(args);
  assert.deepEqual(rows, [
    { name: '-bf', value: '0' },
    { name: '-flags', value: '+cgop' },
    { name: '-strict', value: '' },
  ]);
  assert.deepEqual(fromRows(rows), args);
  const bad = toRows(['-bf', '0', '-vf', 'scale=1:1']);
  const problems = rowProblems(bad);
  assert.equal(problems.length, 1);
  assert.deepEqual([problems[0].row, problems[0].field], [1, 'name']);
  // A value typed without an option, and a value that is a path.
  assert.deepEqual(
    rowProblems([{ name: '', value: 'x' }]).map((p) => [p.row, p.field]),
    [[0, 'value']],
  );
  assert.deepEqual(
    rowProblems([{ name: '-tune', value: '/tmp/x' }]).map((p) => [p.row, p.field]),
    [[0, 'value']],
  );
});

test('a ladder that copies everything is flagged, an audio-only or video-only transcode is not', () => {
  const copy = { id: 'a', video: 'copy', audio: { codec: 'copy' } };
  assert.equal(copiesEverything({ renditions: [copy] }), true);
  // The default audio is AAC: a rendition without audio of its own transcodes it.
  assert.equal(copiesEverything({ renditions: [{ id: 'a', video: 'copy' }] }), false);
  assert.equal(copiesEverything({ audio: { codec: 'copy' }, renditions: [{ id: 'a', video: 'copy' }] }), true);
  assert.equal(copiesEverything({ renditions: [{ id: 'a', video: 'copy', audio: { codec: 'aac' } }] }), false);
  assert.equal(copiesEverything({ audio: { codec: 'copy' }, renditions: [{ id: 'a', video: { codec: 'h264' } }] }), false);
  // A track that is transcoded counts.
  assert.equal(copiesEverything({ audio: { codec: 'copy' }, audio_tracks: [{ index: 0, audio: { codec: 'aac' } }], renditions: [{ id: 'a', video: 'copy' }] }), false);
  // The profile supplies renditions and default audio.
  assert.equal(copiesEverything({ profile: 'p' }, { renditions: [{ id: 'a', video: 'copy' }], audio: { codec: 'copy' } }), true);
  assert.equal(copiesEverything({}), false);
  assert.match(copyHint({ renditions: [copy] }) ?? '', /nothing is transcoded/);
  assert.equal(copyHint({ renditions: [{ id: 'a', video: 'copy', audio: { codec: 'aac' } }] }), null);
});

test('the audio mode', () => {
  assert.equal(audioMode(undefined), 'inherit');
  assert.equal(audioMode(null), 'inherit');
  assert.equal(audioMode({ codec: 'copy' }), 'copy');
  assert.equal(audioMode({ codec: 'opus' }), 'encode');
  assert.equal(audioMode({}), 'encode');
});
