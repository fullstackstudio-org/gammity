// The Provisioning page: the proposal in groups, the calm status line, the change that adds a
// source (hook, template and source in one write) and the "from <source>" badge.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { ProvisioningItem, ProvisioningSourceStatus } from '../src/lib/api-types.ts';
import {
  addMetadataSource,
  addSource,
  agoWords,
  applicableKeys,
  badgeTitle,
  badgeWords,
  changedFields,
  groupItems,
  ignoreKeys,
  itemWords,
  provisionedOf,
  setIgnored,
  sourceIdFromUrl,
  sourceLine,
  summaryWords,
  templateChoices,
  templateFrom,
  untilWords,
} from '../src/lib/provisionview.ts';
import { managedBy } from '../src/lib/streamrow.ts';

const item = (action: string, key: string, over: Partial<ProvisioningItem> = {}): ProvisioningItem => ({
  action,
  key,
  stream: `a-${key}`,
  changes: [],
  problems: [],
  ...over,
});

test('the proposal is grouped: new, changed, gone, cannot apply', () => {
  const groups = groupItems([
    item('remove', 'old'),
    item('add', 'one'),
    item('update', 'two', { changes: ['name', 'inputs[0].url', 'inputs'] }),
    item('enable', 'back'),
    item('disable', 'gone'),
    item('add', 'bad', { problems: ['no input type is allowed here'] }),
  ]);
  assert.deepEqual(groups.map((g) => g.key), ['new', 'changed', 'gone', 'blocked']);
  assert.deepEqual(groups[0].items.map((i) => i.key), ['one']);
  assert.deepEqual(groups[1].items.map((i) => i.key), ['two', 'back']);
  assert.deepEqual(groups[2].items.map((i) => i.key), ['old', 'gone']);
  assert.deepEqual(groups[3].items.map((i) => i.key), ['bad']);
  assert.deepEqual(groupItems([]), []);
});

test('only items without a problem can be applied', () => {
  const items = [item('add', 'one'), item('add', 'bad', { problems: ['x'] }), item('update', 'two')];
  assert.deepEqual(applicableKeys(items), ['one', 'two']);
});

test('an update names its changed fields once, in plain words', () => {
  const u = item('update', 'k', { changes: ['tvg_id', 'inputs[0].url', 'inputs', 'service_name'] });
  assert.deepEqual(changedFields(u), ['guide id', 'inputs', 'service name']);
  assert.equal(itemWords(u), 'Changes the guide id, inputs, service name');
  assert.equal(itemWords(item('disable', 'k')), 'No longer in the list: turns the stream off');
  assert.equal(itemWords(item('add', 'k')), 'New stream');
});

test('summaryWords counts by group', () => {
  assert.equal(summaryWords([item('add', 'a'), item('add', 'b'), item('update', 'c'), item('remove', 'd')]), '2 new, 1 changed, 1 gone');
  assert.equal(summaryWords([item('add', 'a')]), '1 new');
  assert.equal(summaryWords([]), 'nothing');
});

const NOW = Date.parse('2026-12-04T12:00:00Z');

test('times are said in minutes, hours and days', () => {
  assert.equal(agoWords('2026-12-04T11:59:40Z', NOW), 'just now');
  assert.equal(agoWords('2026-12-04T11:55:00Z', NOW), '5 min ago');
  assert.equal(agoWords('2026-12-04T09:00:00Z', NOW), '3 h ago');
  assert.equal(agoWords('2026-12-02T12:00:00Z', NOW), '2 days ago');
  assert.equal(untilWords('2026-12-04T12:30:00Z', NOW), 'in 30 min');
  assert.equal(untilWords('2026-12-04T12:00:10Z', NOW), 'any moment now');
});

const status = (over: Partial<ProvisioningSourceStatus> = {}): ProvisioningSourceStatus => ({
  apply: 'review',
  channels: 3,
  enabled: true,
  has_answer: true,
  hook: 'h',
  id: 'prov',
  managed: 0,
  pending: { add: 0, disable: 0, enable: 0, problems: 0, remove: 0, update: 0 },
  skipped: 0,
  state: 'ok',
  last_run: { at: '2026-12-04T11:55:00Z', duration_ms: 20, result: 'ok' },
  next_run: '2026-12-04T12:55:00Z',
  ...over,
});

test('the status line says last run, next run and what went wrong', () => {
  const ok = sourceLine(status(), true, NOW);
  assert.equal(ok.tone, 'ok');
  assert.equal(ok.text, 'Last run 5 min ago: 3 channels. Next run in 55 min.');
  assert.equal(ok.problem, null);

  const failing = sourceLine(status({ state: 'failing', error: 'the hook answered 503', last_run: { at: '2026-12-04T11:55:00Z', duration_ms: 1, result: 'failed' } }), true, NOW);
  assert.equal(failing.tone, 'bad');
  assert.equal(failing.problem, 'the hook answered 503');
  assert.match(failing.text, /^Last run failed 5 min ago\./);

  const fresh = sourceLine(status({ state: 'idle', last_run: null, next_run: null }), true, NOW);
  assert.equal(fresh.text, 'Not asked yet. Runs when you ask.');
  assert.equal(sourceLine(status({ next_run: null }), false, NOW).text, 'Last run 5 min ago: 3 channels. The cluster controller runs the schedule.');

  const held = sourceLine(status({ held: 'more than 20% of the streams would go' }), true, NOW);
  assert.equal(held.state, 'Waiting for review');
  assert.equal(held.problem, 'more than 20% of the streams would go');

  assert.equal(sourceLine(status({ enabled: false, state: 'disabled' }), true, NOW).tone, 'off');
  assert.match(sourceLine(status({ skipped: 2, skipped_reason: 'an input type is not allowed' }), true, NOW).text, /2 channels skipped: an input type is not allowed\./);
});

test('the badge reads the marker of a stream', () => {
  const mark = provisionedOf({ id: 'a-news', provisioned: { source: 'prov', key: 'news-hd' } });
  assert.deepEqual(mark, { source: 'prov', key: 'news-hd', missing: false });
  assert.equal(badgeWords(mark!), 'from prov');
  assert.match(badgeTitle(mark!), /provisioning source prov \(channel news-hd\)/);
  assert.match(badgeTitle({ ...mark!, missing: true }), /no longer in the list/);
  assert.equal(provisionedOf({ id: 'x' }), null);
  assert.equal(provisionedOf(undefined), null);
  assert.equal(provisionedOf({ provisioned: { source: '' } }), null);
  assert.equal(managedBy({ provisioned: { source: 'p', key: 'k' } })?.source, 'p');
});

test('a source id is made from the address of the hook', () => {
  assert.equal(sourceIdFromUrl('https://api.provider.example.net/discover', []), 'example');
  assert.equal(sourceIdFromUrl('https://api.provider.example.net/discover', ['example']), 'example-2');
  assert.equal(sourceIdFromUrl('http://127.0.0.1:9100/x', []), 'source');
  assert.equal(sourceIdFromUrl('not a url', []), 'source');
  assert.ok(sourceIdFromUrl('https://averyveryverylongprovidername.example.net/', []).length <= 15);
});

const base = (): Record<string, unknown> => ({
  version: 1,
  streams: [
    { id: 'tpl', name: 'Template', enabled: false, inputs: [] },
    { id: 'live', name: 'Live', inputs: [{ type: 'hls', id: 'main', url: 'https://a.example.net/x.m3u8' }], outputs: [{ type: 'http_ts', id: 'ts' }], provisioned: { source: 'other', key: 'k' } },
    { id: 'plain', name: 'Plain', description: 'd', inputs: [{ type: 'udp', id: 'main', address: '239.0.0.1', port: 1234 }], outputs: [{ type: 'http_ts', id: 'ts' }] },
  ],
});

test('template choices are the disabled streams that a source did not make', () => {
  assert.deepEqual(templateChoices(base()), [{ id: 'tpl', name: 'Template' }]);
  assert.deepEqual(templateChoices({}), []);
});

test('adding a source writes the hook and the source in one change and leaves the original alone', () => {
  const config = base();
  const added = addSource(config, { url: ' https://api.provider.example.net/discover ', template: 'tpl', apply: 'review' });
  assert.equal(added.source, 'example');
  assert.deepEqual((added.config.hooks as { endpoints: unknown[] }).endpoints, [{ type: 'source_discover', id: 'example-channels', url: 'https://api.provider.example.net/discover' }]);
  assert.deepEqual((added.config.provisioning as { sources: unknown[] }).sources, [{ type: 'discover', id: 'example', hook: 'example-channels', template: 'tpl', apply: 'review' }]);
  assert.equal((added.config.streams as unknown[]).length, 3);
  assert.equal(config.hooks, undefined, 'the config that was passed is not changed');
});

test('a template made from an existing stream has its settings but no inputs and is turned off', () => {
  const added = addSource(base(), { url: 'https://hook.example.net/x', template: '', copyFrom: 'plain', apply: 'auto', id: 'prov', refreshS: 900, onMissing: 'remove', idPrefix: 'p-', params: { package: 'basic' }, secret: 'abc' });
  assert.equal(added.template, 'prov-template');
  const streams = added.config.streams as Record<string, unknown>[];
  const tpl = streams.find((s) => s.id === 'prov-template')!;
  assert.equal(tpl.enabled, false);
  assert.deepEqual(tpl.inputs, []);
  assert.deepEqual(tpl.outputs, [{ type: 'http_ts', id: 'ts' }]);
  assert.equal(tpl.description, undefined);
  assert.deepEqual((added.config.provisioning as { sources: unknown[] }).sources, [
    { type: 'discover', id: 'prov', hook: 'prov-channels', template: 'prov-template', apply: 'auto', refresh_s: 900, on_missing: 'remove', id_prefix: 'p-', params: { package: 'basic' } },
  ]);
  assert.equal(((added.config.hooks as { endpoints: { secret?: string }[] }).endpoints[0]).secret, 'abc');
  // The stream it was copied from is untouched.
  assert.deepEqual(streams.find((s) => s.id === 'plain'), (base().streams as Record<string, unknown>[])[2]);
});

test('a copy of a stream made by a source does not carry its marker, and stored secrets are cleared', () => {
  const copy = templateFrom({ id: 'x', provisioned: { source: 's', key: 'k' }, inputs: [{ url: 'http://u:***@h/x' }], outputs: [{ key: '***' }] }, 't', 'T');
  assert.equal(copy.provisioned, undefined);
  assert.deepEqual(copy.outputs, [{ key: '' }]);
});

test('ignoring keys adds them once and stopping removes the list when it is empty', () => {
  const config = addSource(base(), { url: 'https://hook.example.net/x', template: 'tpl', apply: 'review', id: 'prov' }).config;
  const one = ignoreKeys(config, 'prov', ['a', 'b']);
  const two = ignoreKeys(one, 'prov', ['b', 'c']);
  assert.deepEqual((two.provisioning as { sources: { ignore: string[] }[] }).sources[0].ignore, ['a', 'b', 'c']);
  const none = setIgnored(two, 'prov', []);
  assert.equal((none.provisioning as { sources: { ignore?: string[] }[] }).sources[0].ignore, undefined);
});

test('a source of names and logos is added with its hook, covers every stream and applies by itself', () => {
  const config = { streams: [{ id: 'a', name: 'A', inputs: [] }] };
  const done = addMetadataSource(config, { url: 'https://api.cms.example.net/names', secret: 'abc' });
  assert.equal(done.source, 'example');
  assert.equal(done.hook, 'example-names');
  const c = done.config as { hooks: { endpoints: Record<string, unknown>[] }; provisioning: { sources: Record<string, unknown>[] } };
  assert.deepEqual(c.hooks.endpoints, [{ type: 'stream_metadata', id: 'example-names', url: 'https://api.cms.example.net/names', secret: 'abc' }]);
  // Nothing but the type and the hook: apply, covering every stream and the schedule all follow the defaults.
  assert.deepEqual(c.provisioning.sources, [{ type: 'metadata', id: 'example', hook: 'example-names' }]);
  assert.deepEqual(config, { streams: [{ id: 'a', name: 'A', inputs: [] }] }, 'the input is not changed');
  const more = addMetadataSource(config, { url: 'https://cms.example.net/x', apply: 'review', refreshS: 900, streams: ['a', 'tag:news'], params: { site: 'one' } });
  const s = (more.config as { provisioning: { sources: Record<string, unknown>[] } }).provisioning.sources[0];
  assert.deepEqual(s, { type: 'metadata', id: 'example', hook: 'example-names', apply: 'review', refresh_s: 900, streams: ['a', 'tag:news'], params: { site: 'one' } });
});

test('the proposal of a source of names and logos talks about streams, not channels', () => {
  const groups = groupItems([item('update', 'one', { changes: ['name', 'logo'] })], true);
  assert.match(groups[0].hint, /name, logo/);
  assert.match(groupItems([item('update', 'one')])[0].hint, /channel/);
  const line = sourceLine(status({ type: 'metadata', channels: 4 }), true, NOW);
  assert.match(line.text, /4 streams/);
});
