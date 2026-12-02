// Unit test of the EPG settings helpers: `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  exportsOf,
  filterRows,
  guideSentence,
  newExport,
  newSourceId,
  publishedAs,
  renameInExport,
  sortRows,
  sourceRows,
  summaryLine,
  withoutSource,
} from '../src/lib/epgsettings.ts';

const names = (id: string) => (id === 'tvo' ? 'TV Oranje' : undefined);

test('the sentence says where the guide comes from', () => {
  assert.equal(guideSentence({ id: 'a', type: 'eit', stream: 'tvo', services: [26090] }, names), 'From the broadcast (EIT) of stream TV Oranje, service 26090');
  assert.equal(guideSentence({ id: 'a', type: 'eit', stream: 'x' }, names), 'From the broadcast (EIT) of stream x, all services');
  assert.equal(guideSentence({ id: 'a', type: 'eit', adapter: 'a1', services: [1, 2] }), 'From the broadcast (EIT) of DVB adapter a1, 2 services');
  assert.equal(guideSentence({ id: 'a', url: 'https://epg.example.net/nl.xml.gz?token=1' }), 'From an XMLTV URL epg.example.net/nl.xml.gz');
  assert.equal(guideSentence({ id: 'a', path: '/srv/guide.xml' }), 'From an XMLTV file /srv/guide.xml');
});

const sources = [
  { id: 'a07j', type: 'eit', stream: 'tvo', services: [26090] },
  { id: 'nl', url: 'https://x.example/nl.xml' },
  { id: 'zz', type: 'eit', stream: 'tvo' },
];
const exports = [
  { id: 'a07j', sources: ['a07j'], file: '/var/www/epg/tvoranje.xml', channel_id: 'a07j' },
  { id: 'both', sources: ['nl', 'zz'], http: true },
];

test('an export is shown under each source it reads', () => {
  assert.deepEqual(exportsOf(exports, 'nl').map((e) => e.id), ['both']);
  assert.deepEqual(exportsOf(exports, 'zz').map((e) => e.id), ['both']);
  assert.deepEqual(exportsOf([{ id: 'all' }], 'nl').map((e) => e.id), []);
  assert.deepEqual(exportsOf([{ id: 'all' }], 'nl', true).map((e) => e.id), ['all']);
  assert.equal(publishedAs(exports[0]), 'tvoranje.xml · channel id a07j');
  assert.equal(publishedAs(exports[1]), '/epg/both.xml');
  assert.equal(publishedAs({ id: 'x' }), 'Only through the API');
});

test('rows filter, sort and count', () => {
  const failing = { id: 'nl', state: 'error', channels: 0, events: 0, kind: 'xmltv', loads: 0, location: '', refreshing: false, warnings: [] };
  const rows = sourceRows(sources, exports, [failing as never], names);
  assert.equal(rows[0].title, 'TV Oranje');
  assert.equal(filterRows(rows, 'tvoranje', '', false).length, 1);
  assert.equal(filterRows(rows, '', 'eit', false).length, 2);
  assert.equal(filterRows(rows, '', '', true).map((r) => r.id).join(), 'nl');
  assert.equal(sortRows(rows, 'status', 1)[0].id, 'nl');
  assert.equal(summaryLine(rows, exports), '3 guide sources · 3 published · 1 error');
});

test('new entries and renames', () => {
  assert.equal(newSourceId(['guide-1']), 'guide-2');
  assert.deepEqual(newExport('a', ['a']), { id: 'a-2', sources: ['a'], http: true });
  const e = { sources: ['a', 'b'] };
  renameInExport(e, 'a', 'c');
  assert.deepEqual(e.sources, ['c', 'b']);
  assert.deepEqual(withoutSource({ sources: ['a', 'b'] }, 'a'), ['b']);
  assert.equal(withoutSource({ sources: ['a'] }, 'a'), null);
});
