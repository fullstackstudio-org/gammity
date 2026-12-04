// Custom tables: the words of the list and the editor helpers. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { entryProblems, parseEntry, pidText, tableFacts, tableKind, tableLabel, tablePid, withDecoded } from '../src/lib/customtables.ts';

test('kind, PID and facts of an entry', () => {
  assert.equal(tableKind({ table: { type: 'bat' } }), 'BAT');
  assert.equal(tableKind({ table: { type: 'sdt', actual: false } }), 'SDT other');
  assert.equal(tableKind({ hex: ['00', '01'] }), 'Binary (2 sections)');
  assert.equal(tablePid({ table: { type: 'bat' } }), 17);
  assert.equal(tablePid({ table: { type: 'pmt' } }), undefined);
  assert.equal(tablePid({ pid: 300, table: { type: 'bat' } }), 300);
  assert.equal(pidText(17), '17 (0x0011)');
  assert.equal(tableFacts({ table: { type: 'nit' }, mode: 'replace', interval_ms: 1000 }), 'NIT actual · PID 16 (0x0010) · every 1000 ms · replaces the generated table');
  assert.equal(tableLabel({}, 1), 'Custom table 2');
  assert.equal(tableLabel({ name: 'Bouquet' }, 1), 'Bouquet');
});

test('editor text and decoded tables', () => {
  assert.ok(parseEntry('[]').error);
  assert.ok(parseEntry('{').error);
  assert.deepEqual(parseEntry('{"pid":1}').entry, { pid: 1 });
  assert.deepEqual(withDecoded({ name: 'x', pid: 5, hex: ['00'] }, { type: 'pat', transport_stream_id: 1 }), {
    name: 'x',
    pid: 5,
    table: { type: 'pat', transport_stream_id: 1 },
  });
});

test('problems are split per entry', () => {
  const base = 'processing.psi.custom_tables';
  const r = entryProblems(
    [
      { path: base, message: 'needs regenerate' },
      { path: `${base}[1].pid`, message: 'is taken' },
      { path: `${base}[1]`, message: 'same table' },
      { path: 'processing.set_pnr', message: 'other' },
    ],
    base,
    2,
  );
  assert.deepEqual(r.list, ['needs regenerate']);
  assert.deepEqual(r.entries, ['', 'pid: is taken same table']);
});
