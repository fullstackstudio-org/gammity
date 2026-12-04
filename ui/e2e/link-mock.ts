// The link as the dashboard tests see it: a server without link peers whose link state, config,
// test endpoints, catalogue and `link` WebSocket topic are answered here (see link.spec.ts).
import { randomBytes } from 'node:crypto';
import type { Page, Route } from '@playwright/test';

export type Obj = Record<string, unknown>;
export const envelope = (data: unknown, revision = 'rev-1') => ({ status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true, data, revision }) });

export const now = Date.now();
export const origin = { origin: 'link', reason: 'mirror rule "all-hq"', rule: 'all-hq', providers: ['hq'] };

export function overview(extra: Obj = {}): Obj {
  return {
    publishing: true,
    id: 'origin',
    instance: 'inst-1',
    protocol: 1,
    peers: [{ id: 'edge-1', enabled: true, usable: true, streams: 'linked', share: ['ts', 'meta', 'epg', 'preview', 'dvr'], allow: [], max_streams: 1000, sessions: 1, bytes_out: 123_456_789 }],
    sessions: [{ id: 7, peer: 'edge-1', stream: 'demo', transport: 'http', address: '192.0.2.7', bytes: 1_000, since_ms: now - 90_000 }],
    refusals: [{ reason: 'bad_signature', count: 3 }],
    upstreams: [
      {
        id: 'hq',
        url: 'https://hq.example.com:8443',
        peer: 'edge-1',
        publisher: 'hq',
        state: 'up',
        error: null,
        since_ms: now - 600_000,
        clock_skew_ms: 120,
        hint: null,
        version: '0.4.0',
        instance: 'hq-1',
        share: ['ts', 'meta', 'epg', 'dvr'],
        descriptor_fetches: 4,
        streams: [
          {
            id: 'npo1',
            state: 'present',
            generation: 3,
            on_air: true,
            name: 'NPO 1',
            via: ['hq'],
            summary: {
              service: { name: 'NPO 1', tracks: [{ kind: 'video', codec: 'h264', width: 1920, height: 1080, fps: 25 }, { kind: 'audio', codec: 'aac', language: 'nld' }] },
              hints: { keyframe_interval_ms: 2000, segment_s: 6, start_s: 0, timeout_s: 5, srt_latency_ms: 200 },
              on_demand: true,
              epg: true,
              preview: false,
              dvr: true,
              dvr_mirror: false,
            },
          },
        ],
      },
      {
        id: 'dr',
        url: 'https://dr.example.com',
        peer: 'edge-1',
        publisher: 'dr',
        state: 'unauthorized',
        error: 'the other server refused the key: unknown peer or wrong key',
        since_ms: now - 30_000,
        clock_skew_ms: -31_000,
        hint: 'The clocks differ by 31 s; signed requests may be refused.',
        share: [],
        descriptor_fetches: 0,
        streams: [],
      },
    ],
    inputs: [
      {
        stream: 'demo',
        input: 'main',
        upstream_stream: 'npo1',
        state: 'running',
        reason: null,
        provider: 'hq',
        transport: 'http',
        generation: 3,
        via: ['hq'],
        reconnects: 1,
        bytes: 1,
        bitrate_bps: 4_200_000,
        cluster_hop: false,
        providers: [
          { id: 'hq', state: 'ready', error: null },
          { id: 'dr', state: 'unauthorized', error: null },
        ],
      },
    ],
    mirrors: [{ id: 'all-hq', enabled: true, from: ['hq'], streams: 12 }],
    derived_warnings: [],
    ...extra,
  };
}

export const linkConfig = (): Obj => ({
  id: 'origin',
  peers: [{ id: 'edge-1', key: '***' }],
  upstreams: [
    { id: 'hq', url: 'https://hq.example.com:8443', peer: 'edge-1', key: '***' },
    { id: 'dr', url: 'https://dr.example.com', peer: 'edge-1', key: '***' },
  ],
  mirrors: [{ id: 'all-hq', from: ['hq'] }],
});

export interface Mock {
  /** The `link` section of the config the server "has". */
  link: Obj | undefined;
  revision: string;
  overview: Obj;
  puts: { ifMatch: string | undefined; body: { link?: { peers?: Obj[]; upstreams?: Obj[] } } }[];
  tests: { path: string; body: Obj }[];
  /** Everything the page sent that contains `needle`, as `METHOD path`. */
  sent: (needle: string) => string[];
  /** Pushes a `link.update` over the socket. */
  push: (overview: Obj) => void;
  /** Config streams to change (stream id to the part to merge in). */
  streams: Record<string, Obj>;
  /** Changes to the rows of the stream table (stream id to the fields to set). */
  rows: Record<string, Obj>;
  /** Replaces what `GET /streams/{id}` answers for a stream. */
  stream: Record<string, (data: Obj) => Obj>;
}

const NO_LEGACY = { peers: 0, upstreams: 0, mirrors: 0, cluster_nodes: 0, servers: 0 };

/** The Nodes list as the link state and the config of the mock say it: one row per peer (downstream) and upstream. */
export function nodesOverviewOf(mock: Pick<Mock, 'link' | 'overview'>): Obj {
  const cfg = (mock.link ?? {}) as { peers?: Obj[]; upstreams?: Obj[] };
  const ov = mock.overview as { peers: Obj[]; upstreams: Obj[] };
  const rows: Obj[] = [];
  for (const u of cfg.upstreams ?? []) {
    const view = ov.upstreams.find((v) => v.id === u.id) as Obj | undefined;
    const state = u.enabled === false ? 'disabled' : String(view?.state ?? 'connecting');
    rows.push({
      id: u.id,
      relation: 'upstream',
      spelling: 'link.upstreams',
      this_server: false,
      name: null,
      address: u.url,
      roles: [],
      state,
      state_reason: view?.error ?? null,
      summary: '',
      version: view?.version ?? null,
      live: { kind: 'upstream', state, clock_skew_ms: view?.clock_skew_ms ?? null, streams: ((view?.streams as unknown[]) ?? []).length, pulls: 0 },
    });
  }
  for (const p of cfg.peers ?? []) {
    const view = ov.peers.find((v) => v.id === p.id) as Obj | undefined;
    const sessions = Number(view?.sessions ?? 0);
    rows.push({
      id: p.id,
      relation: 'downstream',
      spelling: 'link.peers',
      this_server: false,
      name: null,
      address: null,
      roles: [],
      state: p.enabled === false ? 'disabled' : sessions > 0 ? 'active' : 'idle',
      summary: '',
      live: { kind: 'downstream', usable: true, sessions, bytes: Number(view?.bytes_out ?? 0) },
    });
  }
  return { self: { id: null, cluster: false, link_id: (mock.overview as Obj).id }, legacy: { ...NO_LEGACY, peers: (cfg.peers ?? []).length, upstreams: (cfg.upstreams ?? []).length }, nodes: rows };
}

/** `GET /nodes/{id}`: the row, the entry as written (keys as `***`) and what flows. */
export function nodeDetailOf(mock: Pick<Mock, 'link' | 'overview'>, id: string): Obj | null {
  const overview = nodesOverviewOf(mock);
  const entries = (overview.nodes as Obj[])
    .filter((r) => r.id === id)
    .map((row) => {
      const list = ((mock.link ?? {}) as Obj)[row.relation === 'upstream' ? 'upstreams' : 'peers'] as Obj[];
      const entry = list.find((e) => e.id === id);
      const ov = mock.overview as { sessions: Obj[]; upstreams: Obj[] };
      return row.relation === 'downstream'
        ? { row, entry, sessions: ov.sessions.filter((x) => x.peer === id) }
        : { row, entry, streams: (ov.upstreams.find((u) => u.id === id)?.streams as unknown[]) ?? [] };
    });
  return entries.length > 0 ? { id, entries } : null;
}

export async function mockLink(page: Page, init: { link?: Obj; overview?: Obj } = {}): Promise<Mock> {
  const requests: { method: string; url: string; body: string }[] = [];
  const mock: Mock = {
    link: init.link,
    revision: 'rev-1',
    overview: init.overview ?? overview(),
    puts: [],
    tests: [],
    sent: (needle) => requests.filter((r) => r.body.includes(needle)).map((r) => `${r.method} ${new URL(r.url).pathname}`),
    push: () => {},
    streams: {},
    rows: {},
    stream: {},
  };
  page.on('request', (r) => requests.push({ method: r.method(), url: r.url(), body: r.postData() ?? '' }));

  const sockets: { send: (m: string) => void }[] = [];
  mock.push = (o) => {
    mock.overview = o;
    for (const s of sockets) {
      s.send(JSON.stringify({ type: 'link.update', ...o }));
      s.send(JSON.stringify({ type: 'nodes.update', ...nodesOverviewOf(mock) }));
    }
  };
  await page.routeWebSocket(/\/api\/v1\/ws/, (ws) => {
    const server = ws.connectToServer();
    sockets.push(ws);
    ws.onMessage((m) => {
      server.send(m);
      try {
        const j = JSON.parse(String(m)) as { type?: string; topics?: string[] };
        if (j.type === 'subscribe' && j.topics?.includes('link')) ws.send(JSON.stringify({ type: 'link.snapshot', ...mock.overview }));
        if (j.type === 'subscribe' && j.topics?.includes('nodes')) ws.send(JSON.stringify({ type: 'nodes.snapshot', ...nodesOverviewOf(mock) }));
      } catch {
        // Not JSON: nothing to answer.
      }
    });
    server.onMessage((m) => {
      try {
        const j = JSON.parse(String(m)) as { type?: string; streams?: Obj[]; changed?: Obj[] };
        // The server under test has no link: its own (empty) link and nodes messages never reach the page.
        if (String(j.type).startsWith('link.') || String(j.type).startsWith('nodes.')) return;
        const patch = (rows: Obj[] | undefined) => rows?.forEach((r) => Object.assign(r, mock.rows[String(r.id)] ?? {}));
        if (j.type === 'streams.snapshot') patch(j.streams);
        if (j.type === 'streams.update') patch(j.changed);
        ws.send(JSON.stringify(j));
        return;
      } catch {
        // Not JSON: passed on as it is.
      }
      ws.send(m);
    });
  });

  await page.route('**/api/v1/link', (route) => route.fulfill(envelope(mock.overview)));
  await page.route('**/api/v1/nodes', (route) => (route.request().method() === 'GET' ? route.fulfill(envelope(nodesOverviewOf(mock))) : route.fallback()));
  await page.route(/\/api\/v1\/nodes\/[^/]+$/, (route) => {
    const detail = nodeDetailOf(mock, decodeURIComponent(new URL(route.request().url()).pathname.split('/').pop() ?? ''));
    return route.request().method() === 'GET' && detail ? route.fulfill(envelope(detail)) : route.fallback();
  });
  await page.route('**/api/v1/nodes/test', (route) => {
    mock.tests.push({ path: new URL(route.request().url()).pathname, body: route.request().postDataJSON() });
    return route.fulfill(envelope({ ok: true, summary: 'Connected to gammity 0.4.0 (link protocol 1)', details: [{ label: 'Clock skew', value: '120 ms' }], latency_ms: 42 }));
  });
  // A key is made by the server (POST /secrets/generate): 64 hex digits here.
  await page.route('**/api/v1/secrets/generate', (route) => route.fulfill(envelope({ secret: randomBytes(32).toString('hex') })));
  await page.route('**/api/v1/config', async (route) => {
    const method = route.request().method();
    if (method === 'PUT') {
      const body = route.request().postDataJSON() as { link?: Obj };
      mock.puts.push({ ifMatch: route.request().headers()['if-match'], body: body as never });
      mock.link = body.link;
      mock.revision = `rev-${mock.puts.length + 1}`;
      return route.fulfill(envelope({ revision: mock.revision }, mock.revision));
    }
    if (method !== 'GET') return route.continue();
    const response = await route.fetch();
    const json = await response.json();
    if (mock.link) json.data.config.link = mock.link;
    else delete json.data.config.link;
    for (const s of json.data.config.streams ?? []) Object.assign(s, mock.streams[s.id] ?? {});
    json.data.status.revision = mock.revision;
    json.revision = mock.revision;
    return route.fulfill({ response, json });
  });
  await page.route('**/api/v1/config/plan', (route) =>
    route.fulfill(envelope({ base_revision: mock.revision, severity: 'none', summary: 'No stream restarts.', items: [], validation: { valid: true, problems: [] } })),
  );
  await page.route('**/api/v1/link/*/test', (route: Route) => {
    // The dashboard asks with OPTIONS whether the endpoint exists; only a POST is a test.
    if (route.request().method() !== 'POST') return route.fallback();
    mock.tests.push({ path: new URL(route.request().url()).pathname, body: route.request().postDataJSON() });
    return route.fulfill(envelope({ ok: true, summary: 'Connected to gammity 0.4.0 (link protocol 1)', details: [{ label: 'Clock skew', value: '120 ms' }], latency_ms: 42 }));
  });
  await page.route('**/api/v1/link/upstreams/*/catalogue', (route) =>
    route.fulfill(
      envelope({
        upstream: 'hq',
        truncated: false,
        streams: [
          { id: 'npo1', name: 'NPO 1', category: 'news', codecs: ['h264', 'aac'], on_air: true },
          { id: 'rtl4', name: 'RTL 4', codecs: ['hevc'], on_air: true },
          { id: 'bbc1', name: 'BBC One', on_air: false },
        ],
      }),
    ),
  );
  await page.route(/\/api\/v1\/streams\/[^/]+$/, async (route) => {
    const id = new URL(route.request().url()).pathname.split('/').pop() ?? '';
    if (route.request().method() !== 'GET' || !mock.stream[id]) return route.fallback();
    const response = await route.fetch();
    const json = await response.json();
    json.data = mock.stream[id](json.data);
    return route.fulfill({ response, json });
  });
  await page.route(/\/api\/v1\/streams\/[^/]+\/dvr$/, (route) => {
    const id = new URL(route.request().url()).pathname.split('/').slice(-2)[0];
    if (id !== 'second') return route.fallback();
    return route.fulfill(
      envelope({
        stream: 'second',
        sync: { mode: 'mirror', provider: 'hq', state: 'syncing', lag_s: 754, bytes_behind: 52_428_800, diverged: 0 },
      }),
    );
  });
  return mock;
}

