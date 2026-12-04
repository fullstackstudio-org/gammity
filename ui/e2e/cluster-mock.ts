// A cluster as the dashboard tests see it: the server under test is a single node without a
// `cluster` section, so the config, the `cluster` WebSocket topic and the cluster endpoints are
// answered here (see cluster.spec.ts). What is checked is what the dashboard does with them.
import type { Page } from '@playwright/test';

export type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

export const envelope = (data: unknown, revision = 'rev-1') => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision }) });
export const failure = (status: number, code: string, message: string) => ({ status, contentType: 'application/json', body: JSON.stringify({ ok: false, error: { code, message } }) });

/** The `cluster` section of the config the mocked server "has". */
export const clusterConfig = (): Obj => ({
  id: 'n1',
  secret: '***',
  nodes: [
    { id: 'n1', url: 'https://n1.test:8443', roles: ['controller', 'ingest', 'dvr'] },
    { id: 'n2', url: 'https://n2.test:8443', api_url: 'https://n2.test:8000', roles: ['controller', 'ingest', 'dvr'] },
    { id: 'n3', url: 'https://n3.test:8443', api_url: 'https://n3.test:8000', roles: ['transcode'] },
    { id: 'n4', url: 'https://n4.test:8443', api_url: 'https://n4.test:8000', roles: ['deliver', 'balancer'] },
  ],
  groups: [
    { id: 'in', nodes: ['n1', 'n2'], roles: ['ingest', 'dvr'] },
    { id: 'tc', nodes: ['n3'], roles: ['transcode'] },
    { id: 'edge', nodes: ['n4'], roles: ['deliver', 'balancer'] },
  ],
});

/** Streams and transcoders with a placement, added to the config the page reads. */
export const placedStreams = (): Obj[] => [
  { id: 'news', inputs: [], outputs: [], placement: { ingest: 'in', deliver: ['edge'], dvr: { group: 'in' } } },
  { id: 'sport', inputs: [], outputs: [], placement: { ingest: 'in', deliver: ['edge'] } },
];
export const placedTranscoders = (): Obj[] => [{ id: 'ladder', source: 'news', renditions: [], placement: { group: 'tc' } }];

const now = Date.now();

function node(id: string, extra: Obj = {}, status: Obj = {}): Obj {
  const cfg = clusterConfig().nodes.find((n: Obj) => n.id === id) as Obj;
  return {
    id,
    url: cfg.url,
    groups: clusterConfig()
      .groups.filter((g: Obj) => g.nodes.includes(id))
      .map((g: Obj) => g.id),
    roles: cfg.roles,
    self: id === 'n1',
    state: 'up',
    state_since_ms: now - 600_000,
    clock_warning: false,
    clock_skew_ms: id === 'n1' ? 0 : 40,
    rtt_ms: 3,
    last_seen_ms_ago: 400,
    status: {
      version: '0.5.0',
      load: { cpu_percent: 35, mbps_out: 120, sessions: 30 },
      capacity: { cpu: 8, mbps_out: 1000, sessions: 200, gpus: [] },
      usage: { cpu: 2, mbps_out: 100 },
      shared: { enabled: true, applied: { term: 3, seq: 4 }, committed: { term: 3, seq: 4 } },
      jobs: [],
      ...status,
    },
    ...extra,
  };
}

export function overview(extra: Obj = {}): Obj {
  return {
    enabled: true,
    node: 'n1',
    protocol: '1.0',
    states: [{ state: 'up', count: 3 }, { state: 'draining', count: 1 }],
    groups: clusterConfig().groups,
    controller: { id: 'n1', term: 7, self: true, role: 'controller', candidates: ['n1', 'n2'], lease_ms: 3000, majority: 2, voted_term: 7 },
    nodes: [
      node('n1', {}, { jobs: [{ id: 'ingest:news', mbps: 8, state: 'running' }, { id: 'ingest:sport', mbps: 4, state: 'running' }] }),
      node('n2', {}, { jobs: [{ id: 'dvr:news#0', mbps: 8, state: 'starting' }] }),
      node('n3', { clock_warning: true, clock_skew_ms: 7400 }, { capacity: { cpu: 16, mbps_out: 1000, sessions: 100, gpus: [{ id: 'nvidia:0', name: 'RTX 2080', sessions: 3, max_sessions: 8, memory_used_mb: 2048, memory_max_mb: 8192, degraded: false }] }, shared: { enabled: true, out_of_sync: true, problems: ['x'] }, jobs: [{ id: 'transcode:ladder', mbps: 6, state: 'running' }] }),
      node('n4', { state: 'draining' }, { draining: true, load: { cpu_percent: 90, mbps_out: 900, sessions: 190 } }),
    ],
    ...extra,
  };
}

export const standbyView = (extra: Obj = {}): Obj => ({
  node: 'n1',
  role: 'active',
  reason: 'higher priority',
  since_ms: now - 3_600_000,
  priority: 100,
  preempt: false,
  transitions: 1,
  forced: false,
  yielded: false,
  dead_after_ms: 1500,
  witness: 'up',
  witnesses: [{ target: 'tcp://w1.test:9', reachable: true }, { target: 'tcp://w2.test:9', reachable: false }],
  peer: { id: 'n2', up: true, role: 'passive', priority: 50, heard_ms_ago: 200 },
  ...extra,
});

const job = (id: string, kind: string, subject: string, group: string, nodeId: string | null, extra: Obj = {}): Obj => ({
  id,
  kind,
  subject,
  group,
  node: nodeId,
  state: nodeId ? 'assigned' : 'pending',
  reported: nodeId ? 'running' : null,
  priority: 0,
  since_ms: now - 120_000,
  ...extra,
});

export function jobs(extra: Obj = {}): Obj {
  return {
    enabled: true,
    controller: 'n1',
    is_controller: true,
    term: 7,
    generation: 12,
    rebalance: 'manual',
    jobs: [
      job('ingest:news', 'ingest', 'news', 'in', 'n1'),
      job('ingest:sport', 'ingest', 'sport', 'in', 'n2'),
      job('transcode:ladder', 'transcode', 'ladder', 'tc', 'n3'),
      job('dvr:news#0', 'dvr', 'news', 'in', 'n2', { reported: 'starting' }),
    ],
    nodes: [
      { id: 'n1', state: 'up', draining: false, jobs: 1, utilisation: 0.3 },
      { id: 'n2', state: 'up', draining: false, jobs: 2, utilisation: 0.5 },
      { id: 'n3', state: 'up', draining: false, jobs: 1, utilisation: 0.4 },
      { id: 'n4', state: 'draining', draining: true, jobs: 0, utilisation: 0 },
    ],
    ...extra,
  };
}

export const dvr = (): Obj => ({
  enabled: true,
  streams: [
    {
      stream: 'news',
      nodes: [
        { node: 'n1', is_self: true, state: 'up', mode: 'record', seconds: 86_400, ranges: [] },
        { node: 'n2', is_self: false, state: 'up', mode: 'mirror', sync_state: 'syncing', provider: 'n1', lag_s: 754, bytes_behind: 52_428_800, seconds: 80_000, ranges: [] },
      ],
    },
  ],
});

export const balancer = (): Obj => ({
  enabled: true,
  max_load: 0.85,
  nodes: [
    { id: 'n4', is_self: false, load: 0.9, share: 0, state: 'draining', status: 'draining', weight: 0.1 },
    { id: 'n5', is_self: false, load: 0.2, share: 1, state: 'up', status: 'available', weight: 0.8, zone: 'ams' },
  ],
  counters: [{ node: 'n5', reason: 'weighted', count: 1200 }],
  decisions: [{ at_ms: now - 5000, family: 'hls', node: 'n5', reason: 'weighted', stream: 'news', client_zone: 'ams' }],
});

/** The cluster nodes as the list of nodes shows them: one neighbor row per node (`GET /nodes`, the `nodes` topic). */
export function nodesOf(ov: Obj): Obj {
  const rows = (ov.nodes as Obj[]).map((n) => ({
    id: n.id,
    relation: 'neighbor',
    spelling: 'cluster.nodes',
    this_server: n.self === true,
    name: null,
    address: n.url,
    roles: n.roles,
    zone: n.zone ?? null,
    state: n.state,
    summary: n.status?.shared?.out_of_sync ? 'Out of sync' : 'In sync',
    version: n.status?.version ?? null,
    live: {
      kind: 'neighbor',
      state: n.state,
      maintenance: n.maintenance ?? (n.state === 'draining' || n.status?.draining ? { active: true } : {}),
      shared: n.status?.shared?.out_of_sync ? false : true,
      load: n.status?.load,
      capacity: n.status?.capacity,
    },
  }));
  return { self: { id: ov.node, cluster: true, link_id: ov.node }, legacy: { peers: 0, upstreams: 0, mirrors: 0, cluster_nodes: 0, servers: 0 }, nodes: rows };
}

/** `GET /nodes/{id}` of a neighbor: its row, its entry and the cluster's view of it. */
export function nodeDetail(ov: Obj, id: string): Obj | null {
  const n = (ov.nodes as Obj[]).find((x) => x.id === id);
  if (!n) return null;
  const row = (nodesOf(ov).nodes as Obj[]).find((x) => x.id === id);
  const cfg = (clusterConfig().nodes as Obj[]).find((x) => x.id === id) ?? {};
  return { id, entries: [{ row, entry: { id, ...cfg }, cluster: n, components: [] }] };
}

export interface Mock {
  live: Obj;
  config: { cluster: Obj | undefined };
  /** Everything the page POSTed under /cluster, as `path body`. */
  posts: { path: string; body: unknown }[];
  /** PUTs of a stream: path and body. */
  streamPuts: { path: string; ifMatch: string | undefined; body: Obj }[];
  push: (live: Obj) => void;
  moves: Obj[];
}

export async function mockCluster(page: Page, init: { overview?: Obj; jobs?: Obj; withPlaced?: boolean } = {}): Promise<Mock> {
  const mock: Mock = {
    live: { overview: init.overview ?? overview({ standby: standbyView() }), jobs: init.jobs ?? jobs(), dvr: dvr(), balancer: balancer() },
    config: { cluster: clusterConfig() },
    posts: [],
    streamPuts: [],
    push: () => {},
    moves: [],
  };
  const sockets: { send: (m: string) => void }[] = [];
  mock.push = (l) => {
    mock.live = l;
    for (const s of sockets) {
      s.send(JSON.stringify({ type: 'cluster.update', ...l }));
      s.send(JSON.stringify({ type: 'nodes.update', ...nodesOf(l.overview) }));
    }
  };
  await page.routeWebSocket(/\/api\/v1\/ws/, (ws) => {
    const server = ws.connectToServer();
    sockets.push(ws);
    ws.onMessage((m) => {
      server.send(m);
      try {
        const j = JSON.parse(String(m)) as { type?: string; topics?: string[] };
        if (j.type === 'subscribe' && j.topics?.includes('cluster')) ws.send(JSON.stringify({ type: 'cluster.snapshot', ...mock.live }));
        if (j.type === 'subscribe' && j.topics?.includes('nodes')) ws.send(JSON.stringify({ type: 'nodes.snapshot', ...nodesOf(mock.live.overview) }));
      } catch {
        // Not JSON: nothing to answer.
      }
    });
    server.onMessage((m) => {
      // The server under test has no cluster: its own (empty) cluster and nodes messages never reach the page.
      try {
        const type = String((JSON.parse(String(m)) as { type?: string }).type);
        if (type.startsWith('cluster.') || type.startsWith('nodes.')) return;
      } catch {
        // Passed on as it is.
      }
      ws.send(m);
    });
  });

  await page.route('**/api/v1/nodes', (route) => (route.request().method() === 'GET' ? route.fulfill(envelope(nodesOf(mock.live.overview))) : route.fallback()));
  await page.route(/\/api\/v1\/nodes\/[^/]+$/, (route) => {
    const detail = nodeDetail(mock.live.overview, decodeURIComponent(new URL(route.request().url()).pathname.split('/').pop() ?? ''));
    return route.request().method() === 'GET' && detail ? route.fulfill(envelope(detail)) : route.fallback();
  });
  await page.route('**/api/v1/config', async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    if (mock.config.cluster) json.data.config.cluster = mock.config.cluster;
    if (init.withPlaced !== false && mock.config.cluster) {
      json.data.config.streams = [...(json.data.config.streams ?? []), ...placedStreams()];
      json.data.config.transcoders = [...(json.data.config.transcoders ?? []), ...placedTranscoders()];
    }
    return route.fulfill({ response, json });
  });
  await page.route('**/api/v1/cluster/**', async (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname + new URL(req.url()).search;
    if (req.method() === 'POST') {
      const body = req.postDataJSON() ?? null;
      mock.posts.push({ path, body });
      if (path.includes('/rebalance')) {
        const preview = path.includes('preview=1');
        return route.fulfill(envelope({ preview, generation: 13, moves: mock.moves }));
      }
      if (path.includes('/move')) return route.fulfill(envelope({ preview: path.includes('preview=1'), generation: 13, moves: [{ job: 'ingest:news', from: 'n1', to: (body as Obj)?.to ?? 'n2', cause: 'manual' }] }));
      if (path.includes('/standby/switch')) return route.fulfill(envelope(mock.live.overview.standby));
      return route.fulfill(envelope({ ok: true }));
    }
    return route.fallback();
  });
  await page.route(/\/api\/v1\/streams\/[^/]+\/plan(\?.*)?$/, (route) =>
    route.fulfill(envelope({ base_revision: 'rev-1', severity: 'none', summary: 'No stream restarts.', items: [], validation: { valid: true, problems: [] } })),
  );
  await page.route(/\/api\/v1\/streams\/[^/]+$/, async (route) => {
    const req = route.request();
    if (req.method() !== 'PUT') return route.fallback();
    mock.streamPuts.push({ path: new URL(req.url()).pathname, ifMatch: req.headers()['if-match'], body: req.postDataJSON() });
    return route.fulfill(envelope({ revision: 'rev-2' }, 'rev-2'));
  });
  return mock;
}
