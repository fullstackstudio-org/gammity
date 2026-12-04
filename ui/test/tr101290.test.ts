// TR 101 290 helpers: grouping per priority, lamps, the CSV export and file names. Run with
// `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Tr101290Indicator, Tr101290Report } from '../src/lib/api-types.ts';
import { byPriority, csvCell, exportName, lampOf, priorityLamp, reportCsv, statusWord } from '../src/lib/tr101290.ts';

const ind = (name: string, priority: number, more: Partial<Tr101290Indicator> = {}): Tr101290Indicator => ({
  name,
  number: `${priority}.1`,
  priority,
  description: '',
  status: 'ok',
  count: 0,
  last_1m: 0,
  last_15m: 0,
  last_1h: 0,
  ...more,
});

const report: Tr101290Report = {
  revision: 7,
  since_ms: 0,
  constant_bitrate: false,
  unreferenced_pids: [],
  missing_pids: [],
  priorities: [
    { priority: 1, error: true, count: 3, last_1m: 3 },
    { priority: 2, error: false, count: 2, last_1m: 0 },
    { priority: 3, error: false, count: 0, last_1m: 0 },
  ],
  indicators: [
    ind('Continuity_count_error', 1, { status: 'error', count: 3, last_1m: 3, first_ms: Date.UTC(2026, 10, 28, 11, 34, 56, 789), last_ms: Date.UTC(2026, 10, 28, 11, 35, 0) }),
    ind('PCR_repetition_error', 2, { count: 2, group: 'PCR_error' }),
    ind('NIT_actual_error', 3, { status: 'not_present', group: 'NIT_error' }),
  ],
};

test('indicators per priority, in report order', () => {
  assert.deepEqual(byPriority(report, 1).map((i) => i.name), ['Continuity_count_error']);
  assert.deepEqual(byPriority(report, 3).map((i) => i.name), ['NIT_actual_error']);
});

test('lamps: red now, amber for earlier errors, grey when not measured', () => {
  assert.equal(lampOf(report.indicators[0]), 'error');
  assert.equal(lampOf(report.indicators[1]), 'degraded');
  assert.equal(lampOf(report.indicators[2]), 'off');
  assert.equal(lampOf(ind('x', 1)), 'onair');
  assert.equal(priorityLamp(report, 1), 'error');
  assert.equal(priorityLamp(report, 2), 'degraded');
  assert.equal(priorityLamp(report, 3), 'onair');
  assert.equal(statusWord('not_applicable'), 'Not measured');
});

test('the CSV has a line per indicator and matches the server columns', () => {
  const csv = reportCsv(report, '=news', 'main');
  const lines = csv.trimEnd().split('\r\n');
  assert.equal(lines.length, 4);
  assert.equal(lines[0], 'stream,side,priority,number,indicator,group,status,count,last_1m,last_15m,last_1h,first,last');
  assert.equal(lines[1], "'=news,input main,1,1.1,Continuity_count_error,,error,3,3,0,0,2026-11-28T11:34:56.789Z,2026-11-28T11:35:00.000Z");
  assert.ok(lines[2].includes('PCR_repetition_error,PCR_error,ok,2'));
  assert.ok(reportCsv(report, 'news', null).split('\r\n')[1].startsWith('news,output,'));
});

test('csv cells and file names are safe', () => {
  assert.equal(csvCell('a,b'), '"a,b"');
  assert.equal(csvCell('say "hi"'), '"say ""hi"""');
  assert.equal(csvCell('+1'), "'+1");
  assert.equal(exportName('news', null, 'csv'), 'tr101290-news.csv');
  assert.equal(exportName('a/b', 'main x', 'json'), 'tr101290-a_b-main_x.json');
});
