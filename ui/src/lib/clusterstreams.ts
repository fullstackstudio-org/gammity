// Helpers of the cluster-wide stream list (`GET /cluster/streams`): the words and lamps of a
// stream on a node, the node filter, the counts above the list and where "Open" goes. Pure
// functions of the API answer; the unit tests load this file on its own.

import type { ClusterStreamCell, ClusterStreams, ClusterStreamsNode, ClusterStreamView } from './api-types';

/** The lamp of a stream state (names of Lamp.svelte). */
export type CellLamp = 'onair' | 'starting' | 'idle' | 'no_input' | 'error' | 'off';

/** The node filter of the stream list: every node, or one node by id. */
export const ALL_NODES = 'all';

const STATE_WORDS: Record<string, string> = {
  onair: 'On air',
  error: 'Error',
  off: 'Off',
  starting: 'Starting',
  idle: 'Idle',
  no_input: 'No input',
};

/** A stream state in words. */
export function stateWord(state: string): string {
  return STATE_WORDS[state] ?? state;
}

/** The lamp of a stream state. */
export function cellLamp(state: string): CellLamp {
  switch (state) {
    case 'onair':
    case 'starting':
    case 'idle':
    case 'no_input':
    case 'error':
      return state;
    default:
      return 'off';
  }
}

const STAGE_WORDS: Record<string, string> = {
  ingest: 'Ingest',
  transcode: 'Transcode',
  dvr: 'Record',
  deliver: 'Deliver',
};

/** The stage of a placed stream on a node in words; empty for a stream of the node's own config. */
export function stageWord(stage: string): string {
  return STAGE_WORDS[stage] ?? '';
}

/** The cell of a stream on a node, or null when the node does not report it. */
export function cellOn(stream: ClusterStreamView, node: string): ClusterStreamCell | null {
  return stream.nodes.find((c) => c.node === node) ?? null;
}

/** Whether a stream matches a search: every word in its name, id or category. */
export function matchesQuery(stream: ClusterStreamView, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const hay = [stream.id, stream.name, stream.category ?? ''].join(' ').toLowerCase();
  return q.split(/\s+/).every((w) => hay.includes(w));
}

/** The streams the list shows: those on the chosen node (all of them for every node) that match the search. */
export function visibleStreams(view: ClusterStreams, node: string, query: string): ClusterStreamView[] {
  return view.streams.filter((s) => (node === ALL_NODES || cellOn(s, node) !== null) && matchesQuery(s, query));
}

/** Whether the stream is not on air somewhere it is enabled: the rows that need a look. */
export function needsAttention(stream: ClusterStreamView): boolean {
  return stream.nodes.some((c) => c.enabled && c.state !== 'onair');
}

/** The node filter that is valid for this answer: the stored one when that node is still in the cluster. */
export function validNode(view: ClusterStreams, stored: string): string {
  if (stored === ALL_NODES) return stored;
  return view.nodes.some((n) => n.id === stored) ? stored : ALL_NODES;
}

/** The line above the list: streams, nodes, and how many are not on air where they should be. */
export function summaryText(view: ClusterStreams, shown: ClusterStreamView[], node: string): string {
  const n = shown.length;
  const streams = `${n} ${n === 1 ? 'stream' : 'streams'}`;
  if (node !== ALL_NODES) {
    const off = shown.filter((s) => {
      const c = cellOn(s, node);
      return c !== null && c.enabled && c.state !== 'onair';
    }).length;
    return off > 0 ? `${streams} on ${node}, ${off} not on air` : `${streams} on ${node}`;
  }
  const nodes = view.nodes.length;
  const attention = shown.filter(needsAttention).length;
  const base = `${streams} on ${nodes} ${nodes === 1 ? 'node' : 'nodes'}`;
  return attention > 0 ? `${base}, ${attention} not on air everywhere` : base;
}

/** Why the streams of a node are not shown live: `null` when they are. */
export function nodeNote(node: ClusterStreamsNode): string | null {
  if (node.source === 'live') return null;
  if (node.source === 'catalogue') return `${node.id}: only its catalogue is known (no disabled streams, no viewers)${node.error ? `: ${node.error}` : ''}.`;
  return `${node.id} does not answer${node.error ? `: ${node.error}` : ''}.`;
}

/**
 * Where "Open" of a stream on a node goes: this dashboard's page of the stream when the node is this
 * one (or the stream is in this node's list too), else the stream on the node's own dashboard; null
 * when neither is known.
 */
export function openHref(stream: ClusterStreamView, node: ClusterStreamsNode): { href: string; external: boolean } | null {
  const here = `#/streams/${encodeURIComponent(stream.id)}`;
  if (node.is_self) return stream.local ? { href: here, external: false } : null;
  const base = node.dashboard_url?.replace(/\/+$/, '');
  if (base) return { href: `${base}/${here}`, external: true };
  return stream.local ? { href: here, external: false } : null;
}

/** What a confirmation of an action on a node says. */
export function actionText(action: 'start' | 'stop' | 'restart', stream: ClusterStreamView, node: string): string {
  switch (action) {
    case 'start':
      return `Turn ${stream.name} on on ${node}?`;
    case 'stop':
      return `Turn ${stream.name} off on ${node}? Viewers there lose it.`;
    default:
      return `Restart ${stream.name} on ${node}? Viewers there see a short break.`;
  }
}

/** The toast after an action worked. */
export function actionDone(action: 'start' | 'stop' | 'restart', stream: ClusterStreamView, node: string): string {
  switch (action) {
    case 'start':
      return `Stream ${stream.name} turned on on ${node}.`;
    case 'stop':
      return `Stream ${stream.name} turned off on ${node}.`;
    default:
      return `Stream ${stream.name} restarted on ${node}.`;
  }
}
