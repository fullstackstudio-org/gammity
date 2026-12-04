// The Nodes list as the dashboard tests see it: the server under test is a single server without
// other nodes, so `GET /nodes`, the conversion and the `nodes` WebSocket topic are answered here
// (see nodes.spec.ts). What is checked is what the dashboard does with the answers.
import type { Page } from '@playwright/test';

export type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any
export const envelope = (data: unknown, revision = 'rev-1') => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision }) });

const none = { peers: 0, upstreams: 0, mirrors: 0, cluster_nodes: 0, servers: 0 };
const row = (id: string, relation: string, live: Obj, extra: Obj = {}): Obj => ({
  id,
  relation,
  spelling: 'nodes',
  this_server: false,
  name: null,
  address: null,
  roles: [],
  state: 'up',
  summary: '',
  live: { kind: relation, ...live },
  ...extra,
});

/** One row per relation, a mutual link, a neighbor in maintenance and this server. */
export function overview(extra: Obj = {}): Obj {
  return {
    self: { id: 'n1', cluster: true, link_id: 'n1' },
    legacy: none,
    nodes: [
      row('n1', 'neighbor', { state: 'up', maintenance: {}, shared: true, load: { cpu_percent: 35, mbps_out: 120, sessions: 30 }, capacity: { cpu: 8, mbps_out: 1000, sessions: 200 } }, { this_server: true, roles: ['controller', 'ingest'], address: 'https://n1.test:8443', version: '0.8.1' }),
      row('n2', 'neighbor', { state: 'draining', maintenance: { active: true, streams: 12, moved: 8 }, shared: true, load: { cpu_percent: 90, sessions: 190 }, capacity: { sessions: 200 } }, { state: 'draining', roles: ['deliver'], zone: 'ams', address: 'https://n2.test:8443', version: '0.8.1' }),
      row('origin', 'upstream', { state: 'up', clock_skew_ms: 3, streams: 12, pulls: 12 }, { address: 'https://origin.test:8443', version: '0.8.1', manage: { url: 'https://origin.test:8000', has_token: true } }),
      row('repair', 'upstream', { state: 'unauthorized', clock_skew_ms: null, streams: 0, pulls: 0 }, { state: 'unauthorized', state_reason: 'The other server refused our key.', address: 'https://repair.test:8443' }),
      row('repair', 'downstream', { usable: true, sessions: 0, bytes: 0 }, { state: 'idle' }),
      row('edge-1', 'downstream', { usable: true, sessions: 2, bytes: 123_456_789 }, { state: 'active' }),
      row('studio', 'managed', { reachable: true, streams: 40, off_air: 2 }, { spelling: 'ui.servers', address: 'https://studio.test:8000', manage: { url: 'https://studio.test:8000', has_token: true } }),
    ],
    ...extra,
  };
}

export interface NodesMock {
  state: Obj;
  /** Everything the page POSTed under /nodes: path (with query), If-Match and body. */
  posts: { path: string; ifMatch: string | undefined; body: unknown }[];
  push: (state: Obj) => void;
}

export async function mockNodes(page: Page, init: Obj = overview()): Promise<NodesMock> {
  const mock: NodesMock = { state: init, posts: [], push: () => {} };
  const sockets: { send: (m: string) => void }[] = [];
  mock.push = (state) => {
    mock.state = state;
    for (const s of sockets) s.send(JSON.stringify({ type: 'nodes.update', ...state }));
  };
  await page.routeWebSocket(/\/api\/v1\/ws/, (ws) => {
    const server = ws.connectToServer();
    sockets.push(ws);
    ws.onMessage((m) => {
      server.send(m);
      try {
        const j = JSON.parse(String(m)) as { type?: string; topics?: string[] };
        if (j.type === 'subscribe' && j.topics?.includes('nodes')) ws.send(JSON.stringify({ type: 'nodes.snapshot', ...mock.state }));
      } catch {
        // Not JSON: nothing to answer.
      }
    });
    server.onMessage((m) => {
      // The server under test has no nodes: its own (empty) nodes messages never reach the page.
      try {
        if (String((JSON.parse(String(m)) as { type?: string }).type).startsWith('nodes.')) return;
      } catch {
        // Passed on as it is.
      }
      ws.send(m);
    });
  });
  await page.route('**/api/v1/nodes', (route) => route.fulfill(envelope(mock.state)));
  return mock;
}
