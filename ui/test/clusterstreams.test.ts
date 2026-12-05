// The helpers of the cluster-wide stream list: the node filter, the search, the line above the
// list, the notes on nodes that do not answer and where "Open" goes.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { ALL_NODES, actionText, cellLamp, nodeNote, openHref, stageWord, stateWord, summaryText, validNode, visibleStreams } from '../src/lib/clusterstreams.ts';

const cell = (node: string, state: string, enabled = true) => ({ node, state, enabled, bitrate_bps: state === 'onair' ? 4e6 : 0, viewers: 2, stage: 'local' });
const node = (id: string, extra: object = {}) => ({ id, is_self: id === 'a', state: 'up', source: 'live', streams: 0, on_air: 0, ...extra });

const view = {
  enabled: true,
  node: 'a',
  nodes: [node('a'), node('b', { dashboard_url: 'https://b.test:8000/' }), node('c', { source: 'none', error: 'connection refused' })],
  streams: [
    { id: 'film', name: 'Film', local: false, nodes: [cell('b', 'off', false)] },
    { id: 'news', name: 'News', category: 'Info', local: true, nodes: [cell('a', 'onair'), cell('b', 'error')] },
    { id: 'sport', name: 'Sport', local: true, nodes: [cell('a', 'onair')] },
  ],
} as never;

test('the node filter keeps the streams of that node; all nodes keeps every stream', () => {
  assert.deepEqual(visibleStreams(view, ALL_NODES, '').map((s) => s.id), ['film', 'news', 'sport']);
  assert.deepEqual(visibleStreams(view, 'b', '').map((s) => s.id), ['film', 'news']);
  assert.deepEqual(visibleStreams(view, 'c', '').map((s) => s.id), []);
});

test('the search finds name, id and category, every word', () => {
  assert.deepEqual(visibleStreams(view, ALL_NODES, 'info').map((s) => s.id), ['news']);
  assert.deepEqual(visibleStreams(view, ALL_NODES, 'spo').map((s) => s.id), ['sport']);
  assert.deepEqual(visibleStreams(view, ALL_NODES, 'news info').map((s) => s.id), ['news']);
  assert.deepEqual(visibleStreams(view, 'a', 'film').map((s) => s.id), []);
});

test('a stored node that left the cluster falls back to all nodes', () => {
  assert.equal(validNode(view, 'b'), 'b');
  assert.equal(validNode(view, 'gone'), ALL_NODES);
  assert.equal(validNode(view, ALL_NODES), ALL_NODES);
});

test('the line above the list counts streams, nodes and what is not on air where it is enabled', () => {
  const all = visibleStreams(view, ALL_NODES, '');
  assert.equal(summaryText(view, all, ALL_NODES), '3 streams on 3 nodes, 1 not on air everywhere');
  const b = visibleStreams(view, 'b', '');
  assert.equal(summaryText(view, b, 'b'), '2 streams on b, 1 not on air');
  const a = visibleStreams(view, 'a', '');
  assert.equal(summaryText(view, a, 'a'), '2 streams on a');
});

test('states, lamps and stages in words', () => {
  assert.equal(stateWord('onair'), 'On air');
  assert.equal(stateWord('no_input'), 'No input');
  assert.equal(cellLamp('error'), 'error');
  assert.equal(cellLamp('something'), 'off');
  assert.equal(stageWord('local'), '');
  assert.equal(stageWord('deliver'), 'Deliver');
  assert.equal(stageWord('dvr'), 'Record');
});

test('a node that does not answer, or only gives its catalogue, gets a note', () => {
  assert.equal(nodeNote(view.nodes[0]), null);
  assert.equal(nodeNote(view.nodes[2]), 'c does not answer: connection refused.');
  assert.match(nodeNote(node('d', { source: 'catalogue' }) as never) ?? '', /only its catalogue/);
});

test('open goes to this dashboard for this node, to the other dashboard for another node', () => {
  const [film, news] = view.streams;
  assert.deepEqual(openHref(news, view.nodes[0]), { href: '#/streams/news', external: false });
  assert.deepEqual(openHref(news, view.nodes[1]), { href: 'https://b.test:8000/#/streams/news', external: true });
  // No dashboard address: this dashboard's page when the stream is here too, else nothing.
  assert.deepEqual(openHref(news, view.nodes[2]), { href: '#/streams/news', external: false });
  assert.equal(openHref(film, view.nodes[2]), null);
  assert.equal(openHref(film, view.nodes[0]), null);
});

test('the confirmation names the stream and the node', () => {
  const news = view.streams[1];
  assert.equal(actionText('restart', news, 'b'), 'Restart News on b? Viewers there see a short break.');
  assert.equal(actionText('stop', news, 'b'), 'Turn News off on b? Viewers there lose it.');
});
