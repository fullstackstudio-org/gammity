// The editors' checks of encoder options and custom ffmpeg arguments, and the copy rules of a
// ladder. The custom arguments are read with extra-args.json, the allow-list the server exports
// (crates/gammity-config/tests/extra_args_table.rs keeps it byte-identical to the Rust table);
// these tests repeat the server's cases. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  OPTIONS,
  allowedNames,
  arity,
  audioFamilies,
  encoderOptionProblems,
  encoderOptionRefused,
  extraArgProblems,
  fromRows,
  rowProblems,
  toRows,
  videoFamilies,
} from '../src/lib/transcode/args.ts';
import { audioMode, copiesEverything, copyHint } from '../src/lib/transcode/copy.ts';

const root = join(fileURLToPath(new URL('.', import.meta.url)), '..', '..');
const rustTable = readFileSync(join(root, 'crates/gammity-config/src/extra_args.rs'), 'utf8');

const H264 = videoFamilies('h264');
const problems = (args: string[]) => extraArgProblems(args, 'video', H264);
const first = (args: string[]) => problems(args)[0] ?? { index: NaN, message: '' };

test('the tables are the ones of the server', () => {
  // Every option of the JSON is in the Rust table source (the JSON itself is checked by Rust).
  for (const o of OPTIONS) assert.ok(rustTable.includes(`"${o.name}"`), o.name);
});

test('typical tuning is accepted', () => {
  for (const args of [
    ['-bf', '0'],
    ['-tune', 'zerolatency'],
    ['-preset', 'p4', '-rc', 'vbr'],
    ['-x264-params', 'ref=3:me=umh'],
    ['-x264-params', 'psy-rd=1.0,0.15:deblock=-1,-1'],
    ['-deblock', '-1:-1', '-psy-rd', '1.0:0.15'],
    ['-maxrate', '4000k', '-bufsize', '8M', '-refs', '3'],
    ['-flags', '+low_delay-loop', '-threads', '4'],
    [],
  ]) {
    assert.deepEqual(problems(args), [], args.join(' '));
  }
  assert.deepEqual(extraArgProblems(['-dialnorm', '-24'], 'audio', audioFamilies('ac3')), []);
  assert.deepEqual(extraArgProblems(['-x265-params', 'ref=4:sao=0'], 'video', videoFamilies('hevc')), []);
});

test('the verified bypasses are refused', () => {
  const cases: [string[], number, RegExp][] = [
    [['-vstats', 'no-signal.png'], 0, /writes a statistics file/],
    [['-ignore_unknown', 'x.ts'], 0, /not in the allowed set/],
    [['-copy_unknown', 'x.ts'], 0, /not in the allowed set/],
    [['-benchmark_all', 'x.ts'], 0, /not in the allowed set/],
    [['-bf'], 0, /needs a value/],
    [['-tag'], 0, /not in the allowed set/],
    [['-tune', '-bf', '0'], 0, /not the option/],
    [['-nocopyts'], 0, /owns the timestamps/],
    [['-vstats_file', 'x'], 0, /statistics/],
    [['-print_graphs_file', 'x'], 0, /not in the allowed set/],
    [['-target', 'pal-dvd'], 0, /container/],
    [['-fpre', 'x'], 0, /preset file/],
    [['-vpre', 'x'], 0, /preset file/],
    [['-pre', 'x'], 0, /preset file/],
    [['-vaapi_device', 'x'], 0, /device/],
    [['-qsv_device', 'x'], 0, /device/],
    [['-sources', 'x'], 0, /not in the allowed set/],
    [['-version'], 0, /not in the allowed set/],
    [['-flags', '+pass1'], 1, /statistics/],
    [['-flags', '-cgop'], 1, /open_gop/],
    [['-bsf', 'setts=ts=0'], 0, /bitstream filter/],
    [['-vbsf', 'setts=ts=0'], 0, /bitstream filter/],
    [['-g', '50'], 0, /gop_s/],
    [['-force_key_frames', 'expr:1'], 0, /gop_s/],
    [['-forced-idr', '0'], 0, /gop_s/],
    [['-sc_threshold', '40'], 0, /gop_s/],
    [['-x264-params', 'keyint=50'], 1, /must not set `keyint`/],
    [['-x264-params', 'nal-hrd=none'], 1, /rate control/],
    [['-x264-params', 'stats=run.log'], 1, /not in the allowed set/],
    [['-tune', 'subfile,,start,0,end,0,,:x'], 1, /protocol/],
    [['-tune', 'gopher:x'], 1, /protocol/],
    [['-tune', '/etc/passwd'], 1, /must not name files/],
    [['-bf:v', '0'], 0, /stream specifier/],
  ];
  for (const [args, index, re] of cases) {
    const p = first(args);
    assert.equal(p.index, index, `${args.join(' ')}: ${p.message}`);
    assert.match(p.message, re, args.join(' '));
  }
  const hevc = extraArgProblems(['-x265-params', 'dolby-vision-rpu=x'], 'video', videoFamilies('hevc'));
  assert.match(hevc[0].message, /not in the allowed set of x265-params keys/);
  const av1 = extraArgProblems(['-svtav1-params', 'fgs-table=x'], 'video', videoFamilies('av1'));
  assert.match(av1[0].message, /not in the allowed set of svtav1-params keys/);
});

test('messages are the server messages', () => {
  // Copied from the Rust validator; the dashboard drops a server message it already shows.
  assert.equal(first(['-vstats', 'x']).message, '"-vstats" is not allowed: writes a statistics file');
  assert.equal(first(['-bf']).message, '"-bf" needs a value after it');
  assert.equal(first(['-bf', '17']).message, 'the value of -bf must be a whole number from 0 to 16');
  assert.equal(first(['-svtav1-params', 'tune=0']).message, '"-svtav1-params" applies to libsvtav1 only; this stream encodes with libx264 or NVENC or QSV or VAAPI or AMF');
  assert.equal(
    extraArgProblems(['-bf', '0'], 'audio', audioFamilies('aac'))[0].message,
    '"-bf" is a video option, not an audio option',
  );
});

test('families: an option none of the stream encoders has is refused', () => {
  assert.match(extraArgProblems(['-rc', 'vbr'], 'video', videoFamilies('mpeg2'))[0].message, /applies to NVENC only/);
  assert.match(extraArgProblems(['-aac_coder', 'fast'], 'audio', audioFamilies('opus'))[0].message, /applies to aac only/);
  // An inherited audio codec can be any encoder.
  assert.deepEqual(extraArgProblems(['-aac_coder', 'fast'], 'audio', audioFamilies(undefined)), []);
  assert.ok(allowedNames('video', videoFamilies('av1')).includes('-svtav1-params'));
  assert.ok(!allowedNames('video', videoFamilies('av1')).includes('-x264-params'));
});

test('shape and limits', () => {
  assert.match(first(['0']).message, /value without an option/);
  assert.equal(first(['-bf', '0', '1']).index, 2);
  assert.match(first(['-bf', '0', '-bf', '1']).message, /given twice/);
  assert.match(first(['-tune', 'café']).message, /printable ASCII/);
  assert.match(first(['-tune', '']).message, /1 to 256 bytes/);
  assert.match(first(['-tune', 'a'.repeat(257)]).message, /1 to 256 bytes/);
  const many = Array.from({ length: 17 }, () => ['-bf', '0']).flat();
  assert.equal(first(many).index, -1);
});

test('encoder options follow the key and value patterns', () => {
  assert.deepEqual(encoderOptionProblems('tune', 'zerolatency'), []);
  assert.deepEqual(encoderOptionProblems('aq-mode', '3'), []);
  assert.deepEqual(encoderOptionProblems('profile', 'high'), []);
  assert.match(encoderOptionProblems('AQ', '3')[0], /lowercase/);
  assert.match(encoderOptionProblems('tune', '/etc/passwd')[0], /Values are/);
  assert.match(encoderOptionProblems('tune', '')[0], /Values are/);
  assert.match(encoderOptionProblems('tune', 'file:x')[0], /must not name files/);
  // Program, container and file options take their own meaning in ffmpeg.
  assert.match(encoderOptionProblems('vstats', 'evil.ts')[0], /"vstats" is not allowed/);
  for (const key of ['copyts', 'nocopyts', 'fflags', 'progress', 'vpre', 'stream_loop', 'bsf', 'x265-stats']) {
    assert.ok(encoderOptionRefused(key), key);
  }
  assert.match(encoderOptionProblems('flags', '+pass1')[0], /pass1 and pass2/);
  // Parameter lists are checked key by key.
  assert.deepEqual(encoderOptionProblems('x264-params', 'ref=3:me=umh', H264), []);
  assert.match(encoderOptionProblems('x264-params', 'keyint=50', H264)[0], /must not set `keyint`/);
  assert.match(encoderOptionProblems('x265-params', 'ref=3', H264)[0], /applies to libx265 only/);
});

test('the editor rows follow the arity of the allow-list', () => {
  assert.equal(arity('video', '-bf'), 1);
  assert.equal(arity('video', '-nothing'), null);
  const args = ['-bf', '0', '-flags', '-loop', '-deblock', '-1:-1'];
  const rows = toRows(args);
  // A value that starts with `-` stays the value of its option.
  assert.deepEqual(rows, [
    { name: '-bf', value: '0' },
    { name: '-flags', value: '-loop' },
    { name: '-deblock', value: '-1:-1' },
  ]);
  assert.deepEqual(fromRows(rows), args);
  assert.deepEqual(toRows(['-dialnorm', '-24'], 'audio'), [{ name: '-dialnorm', value: '-24' }]);
  // An unknown option takes the next item unless it looks like an option.
  assert.deepEqual(toRows(['-zz', 'x', '-yy', '-bf', '0']), [
    { name: '-zz', value: 'x' },
    { name: '-yy', value: '' },
    { name: '-bf', value: '0' },
  ]);
  const problemsAt = rowProblems(toRows(['-bf', '0', '-vf', 'scale=1:1']), 'video', H264);
  assert.equal(problemsAt.length, 1);
  assert.deepEqual([problemsAt[0].row, problemsAt[0].field], [1, 'name']);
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
  // The builder's order: a rendition's audio overrides a track's.
  assert.equal(copiesEverything({ audio_tracks: [{ index: 0, audio: { codec: 'aac' } }], renditions: [{ id: 'a', video: 'copy', audio: { codec: 'copy' } }] }), true);
  assert.equal(copiesEverything({ audio_tracks: [{ index: 0, audio: { codec: 'copy' } }], renditions: [{ id: 'a', video: 'copy', audio: { codec: 'aac' } }] }), false);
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
