// Sharing per component (Nodes plan, task 11): the rows of the Sharing section, what a choice writes into
// the `sync` of a node and what Reset takes out again, what leaves a node, and the same rows for the
// defaults of the cluster. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  channelCounts,
  choiceOf,
  choicesOf,
  inheritedOwn,
  kindOf,
  leaving,
  localKeys,
  rowsOf,
  scopeChoiceOf,
  sharingProblem,
  withChoice,
  withScopeChoice,
  type Component,
  type SharedPart,
} from '../src/lib/sharing.ts';

type Obj = Record<string, unknown>;

/** A component as the API answers it for a node that follows the cluster. */
function comp(id: string, label: string, sections: string[], field: string | undefined, extra: Partial<Component> = {}): Component {
  return {
    id,
    label,
    sections,
    field: field as Component['field'],
    state: 'shared',
    source: { kind: 'cluster' },
    overridden: false,
    inherited: { state: 'shared', source: { kind: 'cluster' } },
    detail: 'shared',
    ...extra,
  } as Component;
}

const counts = (taken: number, total: number) => [{ section: 'streams', noun: 'channels', taken, total }];

const table = (extra: Record<string, Partial<Component>> = {}): Component[] =>
  [
    comp('channels', 'Channels', ['streams', 'multiplexes'], undefined, { detail: 'all 182 channels', counts: counts(182, 182) }),
    comp('inputs', 'Inputs', [], 'inputs'),
    comp('outputs', 'Outputs', [], 'outputs'),
    comp('transcoding', 'Transcoding', ['transcoders', 'transcode_profiles'], 'transcode'),
    comp('guide', 'Guide', ['epg'], 'epg'),
    comp('recording', 'Recording', [], 'dvr'),
    comp('access', 'Access', ['auth', 'users', 'api_tokens'], undefined),
    comp('settings', 'Settings', ['settings', 'monitoring', 'logging', 'ui', 'rtmp'], undefined),
  ].map((c) => ({ ...c, ...(extra[c.id] ?? {}) }));

const by = (components: Component[], id: string) => components.find((c) => c.id === id) as Component;
const node = (sync?: Obj): Obj => ({ id: 'gpu-2', relation: 'neighbor', url: 'https://gpu-2.test:8443', ...(sync ? { sync } : {}) });

test('a component is chosen as a list of channels, a field, the transcoding pair or an on-off', () => {
  const t = table();
  assert.deepEqual(t.map((c) => kindOf(c)), ['channels', 'field', 'field', 'transcoding', 'toggle', 'field', 'toggle', 'toggle']);
});

test('channels: a selection by tag is written as the streams of the node, none as none, and Reset takes both out', () => {
  const t = table();
  const channels = by(t, 'channels');
  const picked = withChoice(node(), channels, 'selection', t, null, { ids: [], categories: [], tags: ['hd'] });
  assert.deepEqual(picked.sync, { streams: { tags: ['hd'] } });
  assert.equal(choiceOf(picked, channels, t), 'selection');
  const none = withChoice(picked, channels, 'none', t, null);
  assert.deepEqual(none.sync, { streams: 'none', multiplexes: 'none' });
  assert.equal(choiceOf(none, channels, t), 'none');
  // Reset: the sync is gone, not an empty object.
  const back = withChoice(none, channels, 'inherit', t, null);
  assert.equal('sync' in back, false);
  assert.deepEqual(back, node());
});

test('a selection that names nothing blocks the save', () => {
  const t = table();
  const empty = withChoice(node(), by(t, 'channels'), 'selection', t, null, { ids: [], categories: [], tags: [] });
  assert.match(sharingProblem(empty) ?? '', /at least one/);
  assert.equal(sharingProblem(withChoice(node(), by(t, 'channels'), 'selection', t, null, { ids: ['npo1'], categories: [], tags: [] })), null);
  assert.equal(sharingProblem(node()), null);
});

test('what the node writes for one component leaves the others alone', () => {
  const t = table();
  let e = withChoice(node(), by(t, 'channels'), 'selection', t, null, { ids: [], categories: [], tags: ['hd'] });
  e = withChoice(e, by(t, 'access'), 'none', t, [{ scope: '*', section: 'users', key: 'users' }]);
  e = withChoice(e, by(t, 'inputs'), 'own', t, null);
  assert.deepEqual(e.sync, { streams: { tags: ['hd'] }, local: ['users'], own: ['inputs'] });
  const r = withChoice(e, by(t, 'channels'), 'inherit', t, null);
  assert.deepEqual(r.sync, { local: ['users'], own: ['inputs'] });
  assert.deepEqual(withChoice(r, by(t, 'access'), 'inherit', t, null).sync, { own: ['inputs'] });
});

test('keeping a component local names the parts the node is given, never a section that can only be shared in parts', () => {
  const parts: SharedPart[] = [
    { scope: '*', section: 'settings', key: 'settings.failover' },
    { scope: 'edge', section: 'logging', key: 'logging' },
    { scope: '*', section: 'users', key: 'users:tag=x' },
    { scope: '*', section: 'epg', key: 'epg' },
  ];
  const t = table();
  assert.deepEqual(localKeys(by(t, 'settings'), parts), ['settings.failover', 'logging']);
  assert.deepEqual(localKeys(by(t, 'access'), parts), ['users']);
  // Without the list of parts it names the sections that can be named whole.
  assert.deepEqual(localKeys(by(t, 'settings'), null), ['monitoring', 'logging', 'ui', 'rtmp']);
  const none = withChoice(node(), by(t, 'settings'), 'none', t, parts);
  assert.deepEqual(none.sync, { local: ['settings.failover', 'logging'] });
  assert.equal(choiceOf(none, by(t, 'settings'), t), 'none');
  assert.equal('sync' in withChoice(none, by(t, 'settings'), 'inherit', t, parts), false);
});

test('own fields: the node keeps what it asks for and falls back to the cluster when that equals it', () => {
  const t = table();
  const inputs = by(t, 'inputs');
  const own = withChoice(node(), inputs, 'own', t, null);
  assert.deepEqual(own.sync, { own: ['inputs'] });
  assert.equal(choiceOf(own, inputs, t), 'own');
  const two = withChoice(own, by(t, 'recording'), 'own', t, null);
  assert.deepEqual(two.sync, { own: ['inputs', 'dvr'] });
  assert.equal('sync' in withChoice(withChoice(two, inputs, 'inherit', t, null), by(t, 'recording'), 'inherit', t, null), false);
});

test('when the cluster says every node keeps its own, a node can take the shared one, and Reset follows the cluster', () => {
  const t = table({ inputs: { state: 'own', inherited: { state: 'own', source: { kind: 'cluster' } } } });
  const inputs = by(t, 'inputs');
  assert.deepEqual(inheritedOwn(t), ['inputs']);
  assert.deepEqual(choicesOf(inputs, t).map((c) => c.key), ['inherit', 'shared']);
  const shared = withChoice(node(), inputs, 'shared', t, null);
  assert.deepEqual(shared.sync, { own: [] });
  assert.equal(choiceOf(shared, inputs, t), 'shared');
  assert.equal('sync' in withChoice(shared, inputs, 'inherit', t, null), false);
});

test('transcoding: profiles only leaves the transcoders out, none keeps the profiles local too', () => {
  const t = table();
  const tc = by(t, 'transcoding');
  const parts: SharedPart[] = [{ scope: '*', section: 'transcode_profiles', key: 'transcode_profiles' }, { scope: '*', section: 'transcoders', key: 'transcoders' }];
  const profiles = withChoice(node(), tc, 'profiles', t, parts);
  assert.deepEqual(profiles.sync, { transcoders: 'none' });
  assert.equal(choiceOf(profiles, tc, t), 'profiles');
  const none = withChoice(profiles, tc, 'none', t, parts);
  assert.deepEqual(none.sync, { transcoders: 'none', local: ['transcode_profiles'] });
  assert.equal(choiceOf(none, tc, t), 'none');
  assert.equal('sync' in withChoice(none, tc, 'inherit', t, parts), false);
});

test('a row says the value, where it comes from, and whether the node overrides it', () => {
  const t = table({ channels: { state: 'selection', source: { kind: 'node' }, overridden: true, detail: '42 of 182 channels', counts: counts(42, 182), inherited: { state: 'shared', source: { kind: 'cluster' } } } });
  const saved = node({ streams: { tags: ['hd'] } });
  const rows = rowsOf(t, saved, saved, null);
  const ch = rows.find((r) => r.id === 'channels');
  assert.equal(ch?.value, '42 of 182 channels');
  assert.equal(ch?.from, 'Set on this node');
  assert.equal(ch?.overridden, true);
  assert.equal(ch?.changed, false);
  const inputs = rows.find((r) => r.id === 'inputs');
  assert.equal(inputs?.value, 'Shared in full');
  assert.equal(inputs?.from, 'From the cluster');
  assert.equal(inputs?.overridden, false);
});

test('a row of something nobody shares has nothing to choose', () => {
  const t = table({ access: { state: 'local', detail: 'not shared', source: { kind: 'none' }, inherited: { state: 'local', source: { kind: 'none' } } } });
  const row = rowsOf(t, node(), node(), null).find((r) => r.id === 'access');
  assert.equal(row?.shared, false);
  assert.equal(row?.value, 'Not shared by the cluster');
  assert.equal(row?.from, 'Nobody shares it');
});

test('a group is named where a component comes from', () => {
  const t = table({ guide: { source: { kind: 'group', id: 'edge' }, inherited: { state: 'shared', source: { kind: 'group', id: 'edge' } } } });
  assert.equal(rowsOf(t, node(), node(), null).find((r) => r.id === 'guide')?.from, 'From group edge');
});

test('an unsaved choice shows what it would make of the row, with the live count of the selection', () => {
  const t = table();
  const channels = [
    { id: 'a', tags: ['hd'] },
    { id: 'b', tags: ['hd', 'news'] },
    { id: 'c', tags: [] },
    { id: 'd', category: 'sport' },
  ];
  const draft = withChoice(node(), by(t, 'channels'), 'selection', t, null, { ids: [], categories: [], tags: ['hd'] });
  const row = rowsOf(t, draft, node(), channels).find((r) => r.id === 'channels');
  assert.equal(row?.changed, true);
  assert.equal(row?.value, '2 of 4 channels');
  assert.equal(row?.overridden, true);
  const none = rowsOf(t, withChoice(node(), by(t, 'channels'), 'none', t, null), node(), channels).find((r) => r.id === 'channels');
  assert.equal(none?.value, 'None of the channels');
});

test('narrowing the channels by tag names how many leave the node, and Reset names how many come back', () => {
  const t = table({ channels: { counts: counts(182, 182) } });
  const channels = Array.from({ length: 182 }, (_, i) => ({ id: `c${i}`, tags: i < 170 ? ['hd'] : ['sd'] }));
  const narrowed = withChoice(node(), by(t, 'channels'), 'selection', t, null, { ids: [], categories: [], tags: ['sd'] });
  assert.deepEqual(leaving('gpu-2', t, node(), narrowed, channels), [
    '170 channels leave gpu-2. They stop running there; a channel changed on gpu-2 itself stays.',
  ]);
  // The node as it is saved after that: it takes 12 of 182. Reset brings 170 back.
  const after = table({ channels: { state: 'selection', source: { kind: 'node' }, overridden: true, detail: '12 of 182 channels', counts: counts(12, 182) } });
  assert.deepEqual(leaving('gpu-2', after, narrowed, node(), channels), ['170 channels come to gpu-2.']);
  // Nothing changed: nothing to say.
  assert.deepEqual(leaving('gpu-2', after, narrowed, narrowed, channels), []);
});

test('choosing none for the channels says that all of them leave, with the number when it is known', () => {
  const t = table();
  const none = withChoice(node(), by(t, 'channels'), 'none', t, null);
  assert.deepEqual(leaving('gpu-2', t, node(), none, null), ['182 channels leave gpu-2. They stop running there; a channel changed on gpu-2 itself stays.']);
  const unknown = table({ channels: { counts: undefined } });
  assert.deepEqual(leaving('gpu-2', unknown, node(), none, null), ['All shared channels leave gpu-2.']);
  assert.deepEqual(channelCounts(unknown[0]), null);
  assert.deepEqual(channelCounts(table()[0]), { taken: 182, total: 182 });
});

test('the other components say how the node follows the cluster', () => {
  const t = table();
  const e = withChoice(withChoice(node(), by(t, 'access'), 'none', t, null), by(t, 'inputs'), 'own', t, null);
  assert.deepEqual(leaving('gpu-2', t, node(), e, null), ['gpu-2 keeps its own inputs on every shared channel.', 'Access is no longer shared with gpu-2; it keeps what it has.']);
});

test('the cluster defaults use the same rows: shared or not, sources only, each node its own', () => {
  const t = table();
  const guide = by(t, 'guide');
  const access = by(t, 'access');
  const inputs = by(t, 'inputs');
  assert.equal(scopeChoiceOf(guide, ['epg.sources'], []), 'sources');
  assert.equal(scopeChoiceOf(guide, ['epg'], []), 'shared');
  assert.equal(scopeChoiceOf(guide, [], []), 'local');
  assert.equal(scopeChoiceOf(access, ['users', 'auth', 'api_tokens'], []), 'shared');
  assert.equal(scopeChoiceOf(access, ['defaults'], []), 'shared');
  assert.equal(scopeChoiceOf(inputs, ['streams'], ['inputs']), 'own');
  assert.equal(scopeChoiceOf(inputs, ['streams'], []), 'shared');
  // Writing: the entries of the component are replaced, the others stay.
  assert.deepEqual(withScopeChoice(guide, ['streams', 'epg'], [], 'sources').share, ['streams', 'epg.sources']);
  assert.deepEqual(withScopeChoice(guide, ['streams', 'epg.sources'], [], 'local').share, ['streams']);
  assert.deepEqual(withScopeChoice(by(t, 'transcoding'), ['streams'], [], 'profiles').share, ['streams', 'transcode_profiles']);
  assert.deepEqual(withScopeChoice(inputs, ['streams'], [], 'own'), { share: ['streams'], own: ['inputs'] });
  assert.deepEqual(withScopeChoice(inputs, ['streams'], ['inputs', 'dvr'], 'shared'), { share: ['streams'], own: ['dvr'] });
  // Under `defaults` a section that is switched off is named as off.
  assert.deepEqual(withScopeChoice(access, ['defaults'], [], 'local').share, ['defaults', 'auth:none', 'users:none', 'api_tokens:none']);
  assert.equal(scopeChoiceOf(access, ['defaults', 'auth:none', 'users:none', 'api_tokens:none'], []), 'local');
});

test('what a component is without the override is said in a phrase', async () => {
  const { inheritedWords } = await import('../src/lib/sharing.ts');
  const t = table();
  assert.equal(inheritedWords(by(t, 'channels')), 'Shared in full by the cluster');
  assert.equal(inheritedWords(comp('x', 'X', ['users'], undefined, { inherited: { state: 'shared', source: { kind: 'group', id: 'edge' } } })), 'Shared in full by group edge');
  assert.equal(inheritedWords(comp('x', 'X', ['users'], undefined, { inherited: { state: 'local', source: { kind: 'none' } } })), 'Not shared by the cluster');
  assert.equal(rowsOf(t, node(), node(), null)[0].inherited, 'Shared in full by the cluster');
});
