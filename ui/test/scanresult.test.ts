// Scan result helpers: transponder order and labels, what already receives a transponder, the search
// across transponders and the CSV. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { AdapterScan, ScanServiceInfo, ScanTransponderInfo } from '../src/lib/api-types.ts';
import { csvCell, csvName, rangeLabel, scanCsv, searchAll, sortTransponders, transponderRows, tuneLabel, allHits } from '../src/lib/scanresult.ts';

const svc = (pnr: number, more: Partial<ScanServiceInfo> = {}): ScanServiceInfo => ({
  pnr, pmt_pid: 100 + pnr, name: `Service ${pnr}`, provider: 'Prov', service_type: 1, scrambled: false, ca_system_ids: [], lcn: null, video: 1, audio: 1, ...more,
});
const tp = (freq: number, services: ScanServiceInfo[], more: Record<string, unknown> = {}, summary?: string): ScanTransponderInfo =>
  ({
    tune: { system: 'dvbc', frequency_mhz: freq, symbol_rate: 6900, modulation: 'qam256', ...more },
    summary: summary ?? `${freq} MHz 6900`,
    origin: 'nit', configured: false, locked: true, complete: true, services,
  }) as unknown as ScanTransponderInfo;
const scan = (transponders: ScanTransponderInfo[]): AdapterScan =>
  ({ adapter: 'c14', scan_id: 1, mode: 'nit', state: 'completed', started_ms: 0, current: 1, total: 1, services_found: 0, transponders }) as unknown as AdapterScan;

const adapters = [
  { id: 'c14', tune: '290 MHz 6900', enabled: true },
  { id: 'c15', tune: '298 MHz 6900', enabled: true },
  { id: 'c16', tune: '306 MHz 6900', enabled: false },
];
const streams = {
  'rtl-7': { inputs: [{ type: 'dvb', adapter: 'c15', pnr: 7 }] },
  other: { inputs: [{ type: 'udp' }] },
};
const result = scan([
  tp(306, [svc(5)]),
  tp(290, [svc(1, { name: 'Een', lcn: 1 }), svc(2, { scrambled: true, ca_system_ids: [0x100] })], {}, '290 MHz 6900'),
  tp(298, [svc(7, { name: 'RTL 7', provider: 'RTL' }), svc(8, { video: 0, service_type: 2, name: 'Radio' })]),
]);

test('labels carry units and the order is ascending frequency', () => {
  assert.equal(tuneLabel(result.transponders[1].tune), '290 MHz · 6900 kS/s · 256-QAM');
  const rows = transponderRows(result, adapters, streams);
  assert.deepEqual(sortTransponders(rows, 'frequency', false).map((r) => r.t.tune && (r.t.tune as { frequency_mhz: number }).frequency_mhz), [290, 298, 306]);
  assert.deepEqual(sortTransponders(rows, 'services', true).map((r) => r.services), [2, 2, 1]);
});

test('polarisation and symbol rate break a frequency tie', () => {
  const sat = (pol: string, sr: number) => tp(11778, [svc(1)], { system: 'dvbs2', polarization: pol, symbol_rate: sr, modulation: undefined }, `11778 ${pol} ${sr}`);
  const rows = transponderRows(scan([sat('v', 27500), sat('h', 30000), sat('h', 22000)]), [], {});
  assert.deepEqual(sortTransponders(rows, 'frequency', false).map((r) => r.t.summary), ['11778 h 22000', '11778 h 30000', '11778 v 27500']);
});

test('adapters that receive a transponder and streams already made from it are found', () => {
  const rows = transponderRows(result, adapters, streams);
  const by = (f: number) => rows.find((r) => (r.t.tune as { frequency_mhz: number }).frequency_mhz === f)!;
  assert.deepEqual(by(290).tunedOn, ['c14']);
  assert.equal(by(290).own, true);
  assert.deepEqual(by(298).holders, ['c15']);
  assert.equal(by(298).inStreams.get(7), 'rtl-7');
  assert.equal(by(298).inStreams.has(8), false);
  assert.deepEqual(by(306).tunedOn, [], 'a disabled adapter does not receive');
});

test('search looks through every transponder by name, provider, service id and LCN', () => {
  const rows = transponderRows(result, adapters, streams);
  const f = { kind: 'all', access: 'all' } as const;
  assert.deepEqual(searchAll(rows, 'rtl', f).map((h) => h.service.pnr), [7]);
  assert.deepEqual(searchAll(rows, 'een', f).map((h) => h.row.t.summary), ['290 MHz 6900']);
  assert.equal(searchAll(rows, '5', f).some((h) => h.service.pnr === 5), true);
  assert.deepEqual(searchAll(rows, '', { kind: 'radio', access: 'all' }).map((h) => h.service.pnr), [8]);
});

test('the CSV has a BOM, one row per service, quoted cells and defused formulas', () => {
  assert.equal(csvCell('a,b'), '"a,b"');
  assert.equal(csvCell('say "hi"'), '"say ""hi"""');
  assert.equal(csvCell('=SUM(A1)'), "'=SUM(A1)");
  assert.equal(csvCell(12), '12');
  const csv = scanCsv(allHits(transponderRows(result, adapters, streams)));
  assert.ok(csv.startsWith('﻿Frequency (MHz),'));
  const lines = csv.trim().split('\r\n');
  assert.equal(lines.length, 1 + 5);
  assert.ok(lines[1].startsWith('290,6900,,256-QAM,,DVB-C,Een,Prov,1,1,TV,Free,,1,1,c14,'));
  assert.ok(lines.some((l) => l.includes('RTL 7') && l.endsWith(',c15,rtl-7')));
  assert.ok(lines.some((l) => l.includes('Scrambled,0x0100')));
});

test('the file name has the adapter and the day', () => {
  assert.match(csvName('c14', new Date(2026, 11, 3, 12).getTime()), /^scan-c14-2026-12-03\.csv$/);
});

test('the range of a saved scan: one frequency, a span, or none', () => {
  assert.equal(rangeLabel(474, 474), '474 MHz');
  assert.equal(rangeLabel(11778, 12188.5), '11778 to 12188.5 MHz');
  assert.equal(rangeLabel(null, null), '-');
  assert.equal(rangeLabel(474, undefined), '-');
});
