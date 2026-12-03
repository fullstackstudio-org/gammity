// The logic of the Transcoding tab of a stream (task 13.13b.6): what the switch writes, which part
// of the stream an output carries and its address, the capacity estimate, the state words, the
// review note and the analysis sources. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { defaultHint } from '../src/lib/defaults.ts';
import { playUrls } from '../src/lib/playurls.ts';
import {
  analysisSources,
  archiveRecords,
  badgeText,
  capacityOf,
  fallbackOf,
  hasLiveText,
  isSlow,
  partIdOf,
  partPath,
  partQuery,
  partState,
  pipelineOf,
  profileOf,
  renditionChoices,
  renditionHint,
  renditionIds,
  reviewKind,
  reviewNote,
  sectionState,
  startSection,
  switchedOff,
  switchedOn,
  toneOf,
} from '../src/lib/transcode/inline.ts';

const root = join(fileURLToPath(new URL('.', import.meta.url)), '..', '..');
const here = { protocol: 'http:', hostname: 'gammity.example', port: '8000' };

type Obj = Record<string, any>;

test('the single preset is one H.264 and AAC rendition at the source size', () => {
  const t = startSection({ preset: 'single' });
  assert.equal(t.renditions.length, 1);
  assert.equal(t.renditions[0].id, 'h264');
  assert.equal(t.renditions[0].video.codec, 'h264');
  assert.equal(t.renditions[0].video.width, undefined);
  assert.deepEqual(t.renditions[0].audio, { codec: 'aac', bitrate_kbps: 128 });
  assert.equal(t.enabled, undefined, 'the default of enabled is on: no key');
});

test('the ladder preset has the four rungs high to low, with unique generated ids', () => {
  const t = startSection({ preset: 'ladder' });
  assert.deepEqual(
    t.renditions.map((r: Obj) => r.id),
    ['1080p', '720p', '480p', '360p'],
  );
  assert.deepEqual(
    t.renditions.map((r: Obj) => r.video.height),
    [1080, 720, 480, 360],
  );
  // The picture is fitted, not stretched, so burn-ins and logos keep their size.
  assert.ok(t.renditions.every((r: Obj) => r.video.resize === 'fit'));
});

test('a ladder of chosen rungs keeps the order of the rungs, not the order of the choice', () => {
  const t = startSection({ preset: 'ladder', rungs: ['360p', '1080p'] });
  assert.deepEqual(
    t.renditions.map((r: Obj) => r.id),
    ['1080p', '360p'],
  );
  // An empty choice falls back to the whole ladder rather than writing no rendition.
  assert.equal(startSection({ preset: 'ladder', rungs: [] }).renditions.length, 4);
});

test('a profile supplies the renditions: none are written', () => {
  const t = startSection({ preset: 'ladder', profile: 'ladder-hd' });
  assert.deepEqual(t, { profile: 'ladder-hd' });
});

test('the section is none, off or on; switching keeps the settings', () => {
  assert.equal(sectionState(undefined), 'none');
  assert.equal(sectionState(null), 'none');
  assert.equal(sectionState({ renditions: [] }), 'on');
  assert.equal(sectionState({ enabled: false }), 'off');
  const on = startSection({ preset: 'single' });
  const off = switchedOff(on);
  assert.equal(off.enabled, false);
  assert.deepEqual(off.renditions, on.renditions);
  assert.deepEqual(switchedOn(off), on, 'switching on again leaves exactly what was there');
});

test('renditions come from the section, else from its profile; first is primary', () => {
  const profiles = [{ id: 'p', renditions: [{ id: 'hd' }, { id: 'sd' }] }];
  assert.deepEqual(renditionIds({ profile: 'p' }, profiles), ['hd', 'sd']);
  assert.deepEqual(renditionIds({ profile: 'p', renditions: [{ id: 'own' }] }, profiles), ['own'], 'renditions of the section replace the profile as a whole');
  assert.deepEqual(renditionIds({ profile: 'missing' }, profiles), []);
  assert.deepEqual(renditionIds(null, profiles), []);
  assert.equal(profileOf({ profile: 'p' }, profiles)?.id, 'p');
});

test('the rendition select of an output', () => {
  const ladder = renditionChoices('hls', ['hd', 'sd']);
  assert.equal(ladder[0].value, '');
  assert.equal(ladder[0].label, 'All renditions (adaptive)');
  assert.deepEqual(
    ladder.map((c) => c.value),
    ['', 'hd', 'sd', 'source'],
  );
  // A TS output has no ladder: not set means the first rendition.
  const udp = renditionChoices('udp', ['hd', 'sd']);
  assert.equal(udp[0].label, 'First rendition (hd)');
  // With one rendition an HLS output is a normal output, and the rendition is not listed twice.
  const one = renditionChoices('hls', ['hd']);
  assert.deepEqual(
    one.map((c) => c.value),
    ['', 'source'],
  );
  assert.equal(one[0].label, 'First rendition (hd)');
  assert.equal(ladder.at(-1)?.label, 'Source (not transcoded)');
});

test('which part serves an output: the first rendition keeps the stream address', () => {
  const ids = ['hd', 'sd', 'ld'];
  assert.equal(partIdOf('tv', undefined, ids), 'tv');
  assert.equal(partIdOf('tv', '', ids), 'tv');
  assert.equal(partIdOf('tv', 'hd', ids), 'tv');
  assert.equal(partIdOf('tv', 'sd', ids), 'tv~sd');
  assert.equal(partIdOf('tv', 'source', ids), 'tv~source');
  assert.equal(partPath('http_ts', 'tv~sd'), '/play/tv~sd');
  assert.equal(partPath('hls', 'tv~sd'), '/hls/tv~sd');
  assert.equal(partPath('dash', 'tv~source'), '/dash/tv~source');
  assert.equal(partPath('udp', 'tv~sd'), null);
});

test('the hint under the select says what the address is', () => {
  const ids = ['hd', 'sd'];
  assert.match(renditionHint('hls', '', ids, 'tv'), /choose between all renditions/);
  assert.match(renditionHint('hls', '', ['hd'], 'tv'), /same as without transcoding/);
  assert.match(renditionHint('http_ts', 'hd', ids, 'tv'), /first rendition.*same as without/);
  assert.match(renditionHint('http_ts', 'sd', ids, 'tv'), /\/play\/tv~sd/);
  assert.match(renditionHint('http_ts', 'source', ids, 'tv'), /before transcoding.*\/play\/tv~source/);
  assert.doesNotMatch(renditionHint('udp', 'sd', ids, 'tv'), /served at/);
});

test('the addresses of a transcoded stream follow the part its outputs carry', () => {
  const stream = {
    id: 'tv',
    inputs: [],
    transcode: { renditions: [{ id: 'hd' }, { id: 'sd' }] },
    outputs: [
      { id: 'hls', type: 'hls' },
      { id: 'ts', type: 'http_ts' },
      { id: 'sd', type: 'http_ts', rendition: 'sd' },
      { id: 'orig', type: 'http_ts', rendition: 'source' },
      { id: 'kept', type: 'http_ts', rendition: 'sd', path: '/play/tv-sd' },
      { id: 'first', type: 'http_ts', rendition: 'hd' },
    ],
  };
  const url = (output: string) => playUrls(stream, null, here).find((u) => u.output === output && u.protocol !== 'Player')?.url;
  assert.equal(url('hls'), 'http://gammity.example:8000/hls/tv/index.m3u8');
  assert.equal(url('ts'), 'http://gammity.example:8000/play/tv');
  assert.equal(url('sd'), 'http://gammity.example:8000/play/tv~sd');
  assert.equal(url('orig'), 'http://gammity.example:8000/play/tv~source');
  assert.equal(url('kept'), 'http://gammity.example:8000/play/tv-sd', 'a path of its own is never rewritten');
  assert.equal(url('first'), 'http://gammity.example:8000/play/tv');
});

test('an rtsp output on a rendition keeps the stream id as its path', () => {
  const stream = {
    id: 'tv',
    inputs: [],
    transcode: { renditions: [{ id: 'hd' }, { id: 'sd' }] },
    outputs: [
      { id: 'r', type: 'rtsp' },
      { id: 'rsd', type: 'rtsp', rendition: 'sd', name: 'tv-sd' },
      { id: 'rsrc', type: 'rtsp', rendition: 'source' },
    ],
  };
  const config = { rtsp: { listeners: [{ bind: '0.0.0.0:8554' }] } };
  const url = (output: string) => playUrls(stream, config, here).find((u) => u.output === output)?.url;
  assert.equal(url('r'), 'rtsp://gammity.example:8554/tv');
  assert.equal(url('rsd'), 'rtsp://gammity.example:8554/tv-sd');
  assert.equal(url('rsrc'), 'rtsp://gammity.example:8554/tv', 'no internal id in an RTSP address');
});

test('a webrtc output offers its WHEP endpoint and the realtime player', () => {
  const stream = {
    id: 'tv',
    inputs: [],
    transcode: { renditions: [{ id: 'hd' }, { id: 'sd' }] },
    outputs: [
      { id: 'w', type: 'webrtc' },
      { id: 'wsd', type: 'webrtc', rendition: 'sd' },
      { id: 'own', type: 'webrtc', path: '/rt/{id}/' },
    ],
  };
  const urls = playUrls(stream, null, here);
  const url = (output: string) => urls.find((u) => u.output === output && u.protocol === 'WHEP')?.url;
  assert.equal(url('w'), 'http://gammity.example:8000/webrtc/tv/whep');
  assert.equal(url('wsd'), 'http://gammity.example:8000/webrtc/tv~sd/whep');
  assert.equal(url('own'), 'http://gammity.example:8000/rt/tv/whep');
  const realtime = urls.filter((u) => u.protocol === 'Realtime');
  assert.equal(realtime.length, 1);
  assert.equal(realtime[0].url, 'http://gammity.example:8000/embed/tv?mode=realtime');
});

test('a switched-off section does not move any address', () => {
  const stream = {
    id: 'tv',
    inputs: [],
    transcode: { enabled: false, renditions: [{ id: 'hd' }, { id: 'sd' }] },
    outputs: [{ id: 'sd', type: 'http_ts', rendition: 'sd' }],
  };
  assert.equal(playUrls(stream, null, here)[0].url, 'http://gammity.example:8000/play/tv');
});

const GPU = { id: 'nvidia:0', enabled: true, degraded: false, max_sessions: 8, sessions: 2 };

test('capacity: a ladder in software needs a process and no GPU', () => {
  const c = capacityOf({
    streamId: 'tv',
    section: { hw: 'none', renditions: [{ id: 'a', video: { codec: 'h264' } }, { id: 'b', video: { codec: 'h264' } }] },
    profiles: [],
    gpus: [GPU],
    workers: [],
    maxProcesses: 8,
  });
  assert.equal(c.gpuSessions, 0);
  assert.equal(c.freeGpuSessions, null);
  assert.equal(c.level, 'ok');
  assert.match(c.lines.join(' '), /CPU only/);
});

test('capacity: GPU sessions are one for decoding plus one per encoded rendition; copies cost none', () => {
  const c = capacityOf({
    streamId: 'tv',
    section: { renditions: [{ id: 'a', video: { codec: 'h264' } }, { id: 'b', video: { codec: 'h264' } }, { id: 'c', video: 'copy' }] },
    profiles: [],
    gpus: [GPU],
    workers: [],
    maxProcesses: 8,
  });
  assert.equal(c.gpuSessions, 3);
  assert.equal(c.freeGpuSessions, 6);
  assert.equal(c.level, 'ok');
});

test('capacity: a GPU that is too full warns and says what happens (on_full)', () => {
  const full = { ...GPU, sessions: 7 };
  const base = { streamId: 'tv', profiles: [], gpus: [full], workers: [], maxProcesses: 8 };
  const renditions = [{ id: 'a', video: { codec: 'h264' } }, { id: 'b', video: { codec: 'h264' } }];
  const cpu = capacityOf({ ...base, section: { renditions } });
  assert.equal(cpu.level, 'warn');
  assert.match(cpu.lines.join(' '), /encoded on the CPU/);
  const fail = capacityOf({ ...base, section: { renditions, on_full: 'fail' } });
  assert.equal(fail.level, 'bad');
  assert.match(fail.lines.join(' '), /will not start/);
  const split = capacityOf({ ...base, section: { renditions, on_full: 'split' } });
  assert.equal(split.level, 'warn');
  assert.match(split.lines.join(' '), /second device/);
});

test('capacity: no free process slot means the queue; the stream\'s own worker does not count against it', () => {
  const workers = Array.from({ length: 8 }, (_, i) => ({ id: `w${i}`, state: 'running' }));
  const section = { hw: 'none', renditions: [{ id: 'a', video: { codec: 'h264' } }] };
  const full = capacityOf({ streamId: 'tv', section, profiles: [], gpus: [], workers, maxProcesses: 8 });
  assert.equal(full.freeProcesses, 0);
  assert.equal(full.level, 'warn');
  assert.match(full.lines.join(' '), /waits in the queue/);
  // The worker of this very stream is replaced by saving: it frees its own slot.
  const own = [...workers.slice(0, 7), { id: 'tv~transcode', state: 'running' }];
  const room = capacityOf({ streamId: 'tv', section, profiles: [], gpus: [], workers: own, maxProcesses: 8 });
  assert.equal(room.freeProcesses, 1);
  assert.equal(room.level, 'ok');
  // Idle and queued workers hold no slot.
  const idle = capacityOf({ streamId: 'tv', section, profiles: [], gpus: [], workers: [{ id: 'x', state: 'idle' }, { id: 'y', state: 'queued' }], maxProcesses: 2 });
  assert.equal(idle.freeProcesses, 2);
});

test('capacity: a pinned GPU that is degraded or missing cannot take it', () => {
  const section = { hw: 'nvenc', device: 'nvidia:1', renditions: [{ id: 'a', video: { codec: 'h264' } }] };
  const c = capacityOf({ streamId: 'tv', section, profiles: [], gpus: [GPU, { ...GPU, id: 'nvidia:1', degraded: true }], workers: [], maxProcesses: 8 });
  assert.equal(c.level, 'bad');
  assert.match(c.lines.join(' '), /No GPU of this node can take it/);
  // The default when the setting is not set.
  assert.equal(capacityOf({ streamId: 'tv', section: null, profiles: [], gpus: [], workers: [], maxProcesses: undefined }).freeProcesses, 8);
});

test('the speed is slow below 0.95 and only while the worker runs', () => {
  assert.equal(isSlow('running', 0.94), true);
  assert.equal(isSlow('running', 0.95), false);
  assert.equal(isSlow('running', 1.02), false);
  assert.equal(isSlow('failed', 0.2), false);
  assert.equal(isSlow('running', null), false);
});

test('states have a tone and a word; colour is never the only signal', () => {
  assert.equal(toneOf('running'), 'ok');
  assert.equal(toneOf('queued'), 'warn');
  assert.equal(toneOf('failed'), 'bad');
  assert.equal(toneOf('unknown'), 'muted');
  assert.equal(toneOf(undefined), 'muted');
  assert.deepEqual(partState('onair'), { label: 'On air', tone: 'ok' });
  assert.deepEqual(partState('error'), { label: 'No picture', tone: 'bad' });
  assert.equal(pipelineOf({ encoder: 'libx264', hw: 'none' }), 'CPU');
  assert.equal(pipelineOf({ encoder: 'h264_nvenc', hw: 'nvenc', device: 'nvidia:0' }), 'nvenc on nvidia:0');
  assert.equal(pipelineOf({}), '-');
});

test('the badge of the stream list', () => {
  assert.equal(badgeText({ renditions: 3 }), 'Transcoded · 3 renditions');
  assert.equal(badgeText({ renditions: 1 }), 'Transcoded · 1 rendition');
  assert.equal(badgeText(null), '');
});

test('the review says what a change does to the transcoding', () => {
  const on = { renditions: [{ id: 'hd' }] };
  assert.equal(reviewKind({ id: 'tv' }, { id: 'tv', transcode: on }), 'on');
  assert.equal(reviewKind({ id: 'tv', transcode: on }, { id: 'tv', transcode: { ...on, enabled: false } }), 'off');
  assert.equal(reviewKind({ id: 'tv', transcode: { ...on, enabled: false } }, { id: 'tv', transcode: on }), 'on');
  assert.equal(reviewKind({ id: 'tv', transcode: on }, { id: 'tv', transcode: { renditions: [{ id: 'hd' }, { id: 'sd' }] } }), 'edit');
  assert.equal(reviewKind({ id: 'tv', transcode: on }, { id: 'tv', transcode: on }), null);
  assert.equal(reviewKind({ id: 'tv', transcode: on }, { id: 'tv' }), 'off');
  assert.equal(reviewKind({ id: 'tv' }, { id: 'tv', name: 'x' }), null);
  // The note names the one restart and that the addresses stay.
  const note = reviewNote('on').join(' ');
  assert.match(note, /restarts the stream once/);
  assert.match(note, /keeps its id and its play URLs/);
  assert.match(reviewNote('off').join(' '), /untranscoded/);
  assert.match(reviewNote('edit').join(' '), /transcoder restarts/);
  assert.deepEqual(reviewNote(null), []);
});

test('the analysis sources: inputs raw, before transcoding, after transcoding per rendition', () => {
  const parts = [
    { id: 'tv', role: 'rendition', rendition: 'hd', primary: true },
    { id: 'tv~source', role: 'source' },
    { id: 'tv~sd', role: 'rendition', rendition: 'sd' },
  ];
  const sources = analysisSources(parts, ['udp-1']);
  assert.deepEqual(
    sources.map((s) => [s.key, s.label, s.part]),
    [
      ['udp-1', 'Input (raw) udp-1', undefined],
      ['part:source', 'Before transcoding', 'source'],
      ['out', 'After transcoding: hd', undefined],
      ['part:sd', 'After transcoding: sd', 'sd'],
    ],
  );
  // Only the parts that are not the stream's own analyzer need a `part` query.
  assert.equal(partQuery(sources[0]), '');
  assert.equal(partQuery(sources[1]), '?part=source');
  assert.equal(partQuery(sources[2]), '');
  assert.equal(partQuery(sources[3]), '?part=sd');
  assert.equal(partQuery(undefined), '');
});

test('what the archive records is said on the Archive tab', () => {
  assert.equal(archiveRecords(undefined, []), null);
  assert.equal(archiveRecords({ enabled: false }, []), null);
  assert.match(archiveRecords({ renditions: [{ id: 'hd' }, { id: 'sd' }] }, []) ?? '', /first rendition \(hd\).*one bit rate/);
  assert.match(archiveRecords({ record: 'source', renditions: [{ id: 'hd' }] }, []) ?? '', /records the source/);
});

test('a burn-in text with a name can change on air, wherever it is set', () => {
  assert.equal(hasLiveText(null), false);
  assert.equal(hasLiveText({ burn: [{ type: 'text', text: 'x' }] }), false);
  assert.equal(hasLiveText({ burn: [{ type: 'text', name: 'lower', text: 'x' }] }), true);
  assert.equal(hasLiveText({ renditions: [{ id: 'hd', video: { codec: 'h264', burn: [{ type: 'text', name: 'n' }] } }] }), true);
});

test('the pinned defaults of a switch-on are settings the schema has, with a default', () => {
  const schema = JSON.parse(readFileSync(join(root, 'schema/gammity.schema.json'), 'utf8')) as { $defs: Record<string, { properties: Record<string, Obj> }> };
  const props = schema.$defs.StreamTranscode.properties;
  const layout = readFileSync(join(root, 'ui/src/lib/form/layout.ts'), 'utf8').match(/StreamTranscode: \[([^\]]*)\]/);
  assert.ok(layout, 'the layout lists the settings a switch-on pins');
  const keys = [...layout[1].matchAll(/'([a-z_]+)'/g)].map((m) => m[1]);
  assert.ok(keys.length >= 3);
  for (const key of keys) {
    assert.ok(key in props, `${key} is a setting of the transcode section`);
    assert.notEqual(props[key].default, undefined, `${key} has a default to pin`);
  }
});

test('the fallback setting: auto by default, a one-line hint, drawn on the Transcoding tab of the stream', () => {
  const schema = JSON.parse(readFileSync(join(root, 'schema/gammity.schema.json'), 'utf8')) as { $defs: Record<string, Obj> };
  const prop = schema.$defs.StreamTranscode.properties.fallback as Obj;
  assert.equal(prop.default, 'auto');
  const values = (schema.$defs.TranscodeFallback.oneOf as Obj[]).map((v) => v.const);
  assert.deepEqual(values, ['auto', 'off']);
  // The form shows "Default: auto" small next to the field while it is empty or differs.
  const shape = { kind: 'enum', node: { ...schema.$defs.TranscodeFallback, ...prop } } as Parameters<typeof defaultHint>[0];
  assert.equal(defaultHint(shape, 'fallback', undefined), 'Default: auto');
  assert.equal(defaultHint(shape, 'fallback', 'off'), 'Default: auto');
  assert.equal(defaultHint(shape, 'fallback', 'auto'), undefined);
  // The hint is the first sentence of the description (the cut hintOf in lib/schema.ts makes).
  const flat = String(prop.description).replace(/`/g, '').replace(/\s*\n\s*/g, ' ').trim();
  const hint = flat.slice(0, flat.search(/[.!?](\s|$)/) + 1);
  assert.equal(hint, "When the transcoder stops, viewers get the stream's slate or fallback video instead of nothing.");
  // Only the Transcoding tab of a stream draws it.
  const tab = readFileSync(join(root, 'ui/src/pages/stream/Transcoding.svelte'), 'utf8');
  assert.match(tab, /\{#if nodes\.fallback\}[\s\S]*?path="transcode\.fallback"/);
});

test('the fallback of a rendition in the renditions table', () => {
  const worker = {
    renditions: [
      { id: 'hd', fallback: { state: 'ready' } },
      { id: 'sd', fallback: { state: 'failed', error: 'ffmpeg exited with 1' } },
      { id: 'ld', fallback: { state: 'rendering' } },
      { id: 'xs', fallback: { state: 'waiting' } },
      { id: 'copy' },
    ],
  };
  assert.deepEqual(fallbackOf(worker, 'hd'), { label: 'Fallback ready', tone: 'ok' });
  assert.deepEqual(fallbackOf(worker, 'sd'), { label: 'Fallback failed', tone: 'bad', error: 'ffmpeg exited with 1' });
  assert.equal(fallbackOf(worker, 'ld')?.tone, 'warn');
  assert.equal(fallbackOf(worker, 'xs')?.tone, 'muted');
  // No fallback (video copied, `fallback: "off"`, no slate input), unknown rendition, no worker.
  assert.equal(fallbackOf(worker, 'copy'), null);
  assert.equal(fallbackOf(worker, 'nope'), null);
  assert.equal(fallbackOf(null, 'hd'), null);
  // The table reads it from the worker's status.
  const tab = readFileSync(join(root, 'ui/src/pages/stream/Transcoding.svelte'), 'utf8');
  assert.match(tab, /fallbackOf\(worker, r\.id\)/);
});
