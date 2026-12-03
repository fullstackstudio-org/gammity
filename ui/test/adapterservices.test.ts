// The service list of an adapter: kind, search and filters. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { AdapterService } from '../src/lib/api-types.ts';
import { filterAdapterServices, serviceKind, trackSummary } from '../src/lib/adapterservices.ts';

const svc = (pnr: number, more: Partial<AdapterService> = {}, kinds: string[] = ['video', 'audio']): AdapterService =>
  ({
    pnr, pmt_pid: 100 + pnr, name: `Service ${pnr}`, provider: 'Prov', service_type: 1, scrambled: false, ca_system_ids: [],
    streams: kinds.map((kind, i) => ({ kind, pid: 200 + i, stream_type: 2 })), ...more,
  }) as unknown as AdapterService;

const all = { kind: 'all', access: 'all', query: '' } as const;

test('kind follows the tracks first, then the service type', () => {
  assert.equal(serviceKind(svc(1)), 'tv');
  assert.equal(serviceKind(svc(2, { service_type: 2 }, ['audio'])), 'radio');
  assert.equal(serviceKind(svc(3, { service_type: 2 }, [])), 'radio');
  assert.equal(serviceKind(svc(4, { service_type: 0x0c }, [])), 'other');
});

test('filters and search combine', () => {
  const list = [svc(1, { name: 'News One' }), svc(2, { name: 'Jazz FM', service_type: 2 }, ['audio']), svc(3, { name: 'Pay TV', scrambled: true })];
  assert.deepEqual(filterAdapterServices(list, all).map((s) => s.pnr), [1, 2, 3]);
  assert.deepEqual(filterAdapterServices(list, { ...all, kind: 'radio' }).map((s) => s.pnr), [2]);
  assert.deepEqual(filterAdapterServices(list, { ...all, access: 'scrambled' }).map((s) => s.pnr), [3]);
  assert.deepEqual(filterAdapterServices(list, { ...all, query: 'news one' }).map((s) => s.pnr), [1]);
  assert.deepEqual(filterAdapterServices(list, { ...all, query: '3' }).map((s) => s.pnr), [3]);
  assert.deepEqual(filterAdapterServices(list, { kind: 'tv', access: 'free', query: 'prov' }).map((s) => s.pnr), [1]);
});

test('tracks in words', () => {
  assert.equal(trackSummary(svc(1, {}, ['video', 'audio', 'audio'])), '1 video, 2 audio');
  assert.equal(trackSummary(svc(1, {}, [])), '');
});
