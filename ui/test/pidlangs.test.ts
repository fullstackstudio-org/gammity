// Suggestions of the Processing tab from the PIDs of the input. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { AnalyzerInfo, InputInfo, PidRow } from '../src/lib/api-types.ts';
import { audioLanguages, liveAnalyzer, pidSuggestions, subtitleLanguages } from '../src/lib/pidlangs.ts';

const row = (r: Partial<PidRow> & Pick<PidRow, 'pid' | 'kind'>): PidRow => ({ bitrate_bps: 0, cc_errors: 0, label: '', packets: 0, pes_length_errors: 0, pes_start_errors: 0, scrambled: false, ...r });
const analyzer = (pids: PidRow[], extra: Partial<AnalyzerInfo> = {}): AnalyzerInfo => ({ onair: true, pids, ...extra }) as AnalyzerInfo;

const a = analyzer(
  [
    row({ pid: 211, kind: 'video', codec: 'H.264' }),
    row({ pid: 221, kind: 'audio', codec: 'MP2', language: 'deu' }),
    row({ pid: 222, kind: 'audio', codec: 'AC-3', language: 'DEU' }),
    row({ pid: 223, kind: 'audio', codec: 'AAC', language: 'nld' }),
    row({ pid: 231, kind: 'teletext', language: 'nld' }),
    row({ pid: 232, kind: 'subtitle', language: 'fra' }),
  ],
  { subtitles: [{ kind: 'teletext', pid: 231, page: 888, language: 'nld', program: 1, convertible: true, hearing_impaired: false }] },
);

test('audio languages: in stream order, one entry per language, with name and carrier', () => {
  const got = audioLanguages(a);
  assert.deepEqual(got.map((s) => s.value), ['deu', 'nld']);
  assert.match(got[0].detail, /^German · audio PID 221, .+; audio PID 222/);
  assert.match(got[1].detail, /^Dutch · audio PID 223/);
});

test('subtitle languages: teletext pages and subtitle PIDs, no duplicate for a PID', () => {
  const got = subtitleLanguages(a);
  assert.deepEqual(got.map((s) => s.value), ['nld', 'fra']);
  assert.equal(got[0].detail, 'Dutch · teletext page 888');
  assert.equal(got[1].detail, 'French · subtitle PID 232');
});

test('PID suggestions: elementary streams only', () => {
  assert.deepEqual(pidSuggestions(a).map((s) => s.value), ['211', '221', '222', '223', '231', '232']);
  assert.match(pidSuggestions(a)[1].detail, /^audio .* deu$/);
});

test('off air: nothing to suggest', () => {
  assert.deepEqual(audioLanguages(null), []);
  assert.deepEqual(subtitleLanguages(analyzer([])), []);
  assert.equal(liveAnalyzer([{ active: true, analyzer: analyzer([]) } as InputInfo]), null);
});

test('liveAnalyzer prefers the active input', () => {
  const idle = analyzer([row({ pid: 1, kind: 'audio', language: 'eng' })]);
  const inputs = [{ active: false, analyzer: idle }, { active: true, analyzer: a }] as InputInfo[];
  assert.equal(liveAnalyzer(inputs), a);
});
