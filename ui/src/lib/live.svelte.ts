// The live state of the dashboard: one WebSocket to /api/v1/ws, kept open with automatic
// reconnects (exponential backoff). Pages read from `live`; nothing else talks to the socket.

import { target } from './target.svelte';
import type {
  AdapterDetail,
  AdapterEventInfo,
  AdapterRow,
  AdapterSample,
  AdapterScan,
  ClusterAlign,
  ClusterLive,
  NodesOverview,
  ConfigStatus,
  ConfigView,
  HistoryBucket,
  HistoryResponse,
  LinkOverview,
  LogLine,
  MuxRow,
  MuxStatus,
  PsiDetail,
  Tr101290Report,
  ServerMessage,
  SessionInfo,
  CasSystemInfo,
  SoftcamInfo,
  StreamEventInfo,
  StreamRow,
  StreamStatus,
  SystemStats,
} from './api-types';
import { auth } from './auth.svelte';
import { api } from './api';
import { shortRevision } from './format';
import { muxesOf, type CfgMux } from './muxcfg';
import { streamsOf, type CfgStream } from './streamcfg';
import { toasts } from './toast.svelte';

export type Connection = 'connecting' | 'open' | 'closed';

/** Samples of bitrate history kept per stream (one per second). */
const SPARK_LEN = 60;
/** Minutes of history kept. */
const HISTORY_KEEP = 60;
/** Log lines kept in the browser. */
export const LOG_KEEP = 2000;
/** The socket counts as stale when nothing arrived for this long (the server sends every second). */
const STALE_AFTER_MS = 3500;
const BACKOFF_START_MS = 500;
const BACKOFF_MAX_MS = 10_000;
/** Seconds of per-stream detail history kept for the charts (10 minutes). */
export const DETAIL_KEEP = 600;
/** Stream events kept per stream. */
const EVENTS_KEEP = 100;
/** Seconds of adapter signal history kept (the server keeps five minutes). */
const ADAPTER_KEEP_S = 300;
/** Adapter events kept per adapter. */
const ADAPTER_EVENTS_KEEP = 100;

/** Per-second samples of one stream, oldest first, at most `DETAIL_KEEP` long. */
export interface DetailHistory {
  times: number[];
  /** Outgoing bit rate, bits per second. */
  outBps: number[];
  /** Bit rate of the input on air, bits per second. */
  inBps: number[];
  /** New continuity errors per second (outgoing stream). */
  cc: number[];
  /** New PES errors per second (outgoing stream). */
  pes: number[];
  /** New PCR discontinuities per second (outgoing stream). */
  pcr: number[];
  /** Viewers (play sessions) of the stream. */
  viewers: number[];
}

function emptyHistory(): DetailHistory {
  return { times: [], outBps: [], inBps: [], cc: [], pes: [], pcr: [], viewers: [] };
}

/** Appends one sample, dropping the oldest beyond the limit (copies, so `$state.raw` sees it). */
function pushSample(h: DetailHistory, sample: { [K in keyof DetailHistory]: number }): DetailHistory {
  const keep = (a: number[], v: number) => {
    const next = a.length >= DETAIL_KEEP ? a.slice(a.length - DETAIL_KEEP + 1) : a.slice();
    next.push(v);
    return next;
  };
  return {
    times: keep(h.times, sample.times),
    outBps: keep(h.outBps, sample.outBps),
    inBps: keep(h.inBps, sample.inBps),
    cc: keep(h.cc, sample.cc),
    pes: keep(h.pes, sample.pes),
    pcr: keep(h.pcr, sample.pcr),
    viewers: keep(h.viewers, sample.viewers),
  };
}

/** Key of the outgoing stream in `psi`. */
export const OUT_SIDE = '';

class LiveState {
  conn = $state<Connection>('connecting');
  lastMessageAt = $state(0);
  now = $state(Date.now());
  retryInSec = $state(0);
  serverVersion = $state('');
  config = $state<ConfigStatus | null>(null);
  /** Stream ids in config order. */
  order = $state<string[]>([]);
  rows = $state<Record<string, StreamRow>>({});
  /** Bitrate history per stream in kbit/s; replaced as a whole every second. */
  spark = $state.raw<Record<string, number[]>>({});
  system = $state<SystemStats | null>(null);
  cpuHistory = $state.raw<number[]>([]);
  logs = $state.raw<LogLine[]>([]);
  logDropped = $state(0);
  /** Closed minutes of the last hour, oldest first. */
  history = $state.raw<HistoryBucket[]>([]);
  historyLoaded = $state(false);
  /** The newest preview picture per stream, from `stream.preview` events. */
  previews = $state.raw<Record<string, { etag: string; time_ms: number }>>({});
  /** Per-stream settings of the running config. */
  streamConfig = $state.raw<Record<string, CfgStream>>({});
  /** Multiplex ids in config order. */
  muxOrder = $state<string[]>([]);
  muxRows = $state<Record<string, MuxRow>>({});
  /** True once the first multiplex snapshot arrived. */
  muxLoaded = $state(false);
  /** Per-multiplex settings of the running config. */
  muxConfig = $state.raw<Record<string, CfgMux>>({});
  /** Latest `multiplex.detail` per watched multiplex. */
  muxDetails = $state.raw<Record<string, MuxStatus>>({});
  /** The PSI/SI tree of the outgoing stream per watched multiplex; null once cleared. */
  muxPsi = $state.raw<Record<string, PsiDetail | null>>({});
  /** The running config as the server sent it (secrets redacted). */
  configRaw = $state.raw<unknown>(null);
  /** Whether the API may write the config file (`GET /config`); false in read-only mode. */
  configWritable = $state(true);
  /** The latest `config.changed` message: editors compare its `seq` and revision with what they loaded. */
  configChange = $state<{ seq: number; revision: string; source: string; streams: string[]; multiplexes: string[] }>({
    seq: 0,
    revision: '',
    source: '',
    streams: [],
    multiplexes: [],
  });
  /** True once the first snapshot arrived. */
  loaded = $state(false);
  /** All client sessions, oldest first; replaced as a whole when something changes. */
  sessions = $state.raw<SessionInfo[]>([]);
  /** True once the first sessions snapshot arrived. */
  sessionsLoaded = $state(false);
  /** Server clock minus browser clock in milliseconds, so session durations count up here. */
  clockOffsetMs = $state(0);
  /** Latest `stream.detail` per watched stream. */
  details = $state.raw<Record<string, StreamStatus>>({});
  /** Browser time the latest detail arrived, per stream. */
  detailAt = $state.raw<Record<string, number>>({});
  /** Charts history per watched stream (kept while the page is open). */
  detailHistory = $state.raw<Record<string, DetailHistory>>({});
  /** PSI/SI trees per stream and side (`OUT_SIDE` or an input id); null once cleared. */
  psi = $state.raw<Record<string, Record<string, PsiDetail | null>>>({});
  /** TR 101 290 reports per stream and side (`OUT_SIDE` or an input id); null once cleared. */
  tr101290 = $state.raw<Record<string, Record<string, Tr101290Report | null>>>({});
  /** Stream events per stream, newest first. */
  events = $state.raw<Record<string, StreamEventInfo[]>>({});
  /** The softcams (topic `cas`, while a page watches it). */
  softcams = $state.raw<SoftcamInfo[]>([]);
  /** The Simulcrypt CA systems (same topic and snapshot as the softcams). */
  casSystems = $state.raw<CasSystemInfo[]>([]);
  /** True once the first `cas.snapshot` arrived (or the server has no softcam support). */
  softcamsLoaded = $state(false);
  /** The gammity link (topic `link`, while a page watches it): peers, pulls, upstreams, inputs, mirror rules. Last wins. */
  link = $state.raw<LinkOverview | null>(null);

  /** Every other server (topic `nodes`, while a page watches it): one row per entry, the older spelling counted. Last wins. */
  nodes = $state.raw<NodesOverview | null>(null);

  /** The cluster (topic `cluster`, while a page watches it): overview, jobs, DVR and balancer of this node. Last wins. */
  cluster = $state.raw<ClusterLive | null>(null);

  /** The alignment sets and aligned streams (topic `align`, while a page watches it). Last wins. */
  align = $state.raw<ClusterAlign | null>(null);
  /** The last `provisioning.changed` revision (topic `provisioning`, while a page watches it); only a different value matters. */
  provisioningRevision = $state<number | null>(null);

  /** The DVB adapters in config order (topic `adapters`, while a page watches it). */
  adapterOrder = $state<string[]>([]);
  adapterRows = $state<Record<string, AdapterRow>>({});
  /** True once the first `adapters.snapshot` arrived (or the server has no DVB support). */
  adaptersLoaded = $state(false);
  /** Latest `adapter.detail` per watched adapter. */
  adapterDetails = $state.raw<Record<string, AdapterDetail>>({});
  /** The signal history of a watched adapter, oldest first (one sample per second). */
  adapterSamples = $state.raw<Record<string, AdapterSample[]>>({});
  /** Events per adapter, newest first. */
  adapterEvents = $state.raw<Record<string, AdapterEventInfo[]>>({});
  /** The latest scan message per adapter. */
  adapterScans = $state.raw<Record<string, AdapterScan>>({});

  private ws: WebSocket | null = null;
  private attempt = 0;
  private retryAt = 0;
  private started = false;
  private ticking = false;
  private lastRevision = '';
  /** Streams with an open detail page, with how many pages watch them. */
  private watched = new Map<string, number>();
  /** Multiplexes with an open detail page, with how many pages watch them. */
  private watchedMux = new Map<string, number>();
  /** Pages that watch the softcams. */
  private casWatchers = 0;
  /** Pages that watch the link. */
  private linkWatchers = 0;
  /** Pages that watch the cluster. */
  private clusterWatchers = 0;
  /** Pages that watch the alignment sets. */
  private alignWatchers = 0;
  /** Pages that watch the provisioning sources. */
  private provisioningWatchers = 0;
  /** Pages that watch the nodes. */
  private nodesWatchers = 0;
  /** Pages that watch the adapter list. */
  private adapterListWatchers = 0;
  /** Adapters with an open detail page, with how many pages watch them. */
  private watchedAdapters = new Map<string, number>();

  /** Config changes are possible: an admin, and the server may write the file. */
  get canEditConfig(): boolean {
    return auth.canAdmin && this.configWritable;
  }

  /** The streams in config order. */
  get streams(): StreamRow[] {
    return this.order.map((id) => this.rows[id]).filter((r): r is StreamRow => r !== undefined);
  }

  /** The multiplexes in config order. */
  get muxes(): MuxRow[] {
    return this.muxOrder.map((id) => this.muxRows[id]).filter((r): r is MuxRow => r !== undefined);
  }

  /** The numbers on screen are not current: disconnected, or the server went quiet. */
  get stale(): boolean {
    return this.conn !== 'open' || this.now - this.lastMessageAt > STALE_AFTER_MS;
  }

  start() {
    if (this.started) return;
    this.started = true;
    if (!this.ticking) {
      this.ticking = true;
      window.setInterval(() => {
        this.now = Date.now();
        if (this.conn === 'closed') {
          this.retryInSec = Math.max(0, Math.ceil((this.retryAt - this.now) / 1000));
        }
      }, 1000);
    }
    this.attempt = 0;
    this.connect();
  }

  /** Closes the socket and stops reconnecting (after logout or when the session ended). */
  stop() {
    this.started = false;
    const ws = this.ws;
    this.ws = null;
    ws?.close();
    this.conn = 'closed';
  }

  /** Forgets everything of the previous server (the dashboard switched servers). */
  reset() {
    this.serverVersion = '';
    this.config = null;
    this.order = [];
    this.rows = {};
    this.spark = {};
    this.system = null;
    this.cpuHistory = [];
    this.logs = [];
    this.logDropped = 0;
    this.history = [];
    this.historyLoaded = false;
    this.previews = {};
    this.streamConfig = {};
    this.muxOrder = [];
    this.muxRows = {};
    this.muxLoaded = false;
    this.muxConfig = {};
    this.muxDetails = {};
    this.muxPsi = {};
    this.configRaw = null;
    this.cluster = null;
    this.align = null;
    this.nodes = null;
    this.loaded = false;
    this.sessions = [];
    this.sessionsLoaded = false;
    this.details = {};
    this.detailAt = {};
    this.detailHistory = {};
    this.psi = {};
    this.tr101290 = {};
    this.events = {};
    this.softcams = [];
    this.softcamsLoaded = false;
    this.link = null;
    this.adapterOrder = [];
    this.adapterRows = {};
    this.adaptersLoaded = false;
    this.adapterDetails = {};
    this.adapterSamples = {};
    this.adapterEvents = {};
    this.adapterScans = {};
  }

  /** Starts the per-second detail of a stream (`stream:<id>`); pair with `unwatchStream`. */
  watchStream(id: string) {
    const n = this.watched.get(id) ?? 0;
    this.watched.set(id, n + 1);
    if (n === 0) this.sendTopics('subscribe', [`stream:${id}`]);
  }

  /** Stops the detail of a stream when no page watches it any more. */
  unwatchStream(id: string) {
    const n = this.watched.get(id) ?? 0;
    if (n <= 1) {
      this.watched.delete(id);
      this.sendTopics('unsubscribe', [`stream:${id}`]);
    } else {
      this.watched.set(id, n - 1);
    }
  }

  /** Starts the per-second detail of a multiplex (`multiplex:<id>`); pair with `unwatchMux`. */
  watchMux(id: string) {
    const n = this.watchedMux.get(id) ?? 0;
    this.watchedMux.set(id, n + 1);
    if (n === 0) this.sendTopics('subscribe', [`multiplex:${id}`]);
  }

  /** Stops the detail of a multiplex when no page watches it any more. */
  unwatchMux(id: string) {
    const n = this.watchedMux.get(id) ?? 0;
    if (n <= 1) {
      this.watchedMux.delete(id);
      this.sendTopics('unsubscribe', [`multiplex:${id}`]);
    } else {
      this.watchedMux.set(id, n - 1);
    }
  }

  /** Starts the softcam updates (`cas`); pair with `unwatchCas`. */
  watchCas() {
    this.casWatchers += 1;
    if (this.casWatchers === 1) this.sendTopics('subscribe', ['cas']);
  }

  /** Stops the softcam updates when no page watches them any more. */
  unwatchCas() {
    this.casWatchers = Math.max(0, this.casWatchers - 1);
    if (this.casWatchers === 0) this.sendTopics('unsubscribe', ['cas']);
  }

  /** Starts the link updates (`link`); pair with `unwatchLink`. */
  watchLink() {
    this.linkWatchers += 1;
    if (this.linkWatchers === 1) this.sendTopics('subscribe', ['link']);
  }

  /** Stops the link updates when no page watches them any more. */
  unwatchLink() {
    this.linkWatchers = Math.max(0, this.linkWatchers - 1);
    if (this.linkWatchers === 0) this.sendTopics('unsubscribe', ['link']);
  }

  /** Starts the provisioning updates (`provisioning`); pair with `unwatchProvisioning`. */
  watchProvisioning() {
    this.provisioningWatchers += 1;
    if (this.provisioningWatchers === 1) this.sendTopics('subscribe', ['provisioning']);
  }

  /** Stops the provisioning updates when no page watches them any more. */
  unwatchProvisioning() {
    this.provisioningWatchers = Math.max(0, this.provisioningWatchers - 1);
    if (this.provisioningWatchers === 0) this.sendTopics('unsubscribe', ['provisioning']);
  }

  /** Starts the cluster updates (`cluster`); pair with `unwatchCluster`. */
  watchCluster() {
    this.clusterWatchers += 1;
    if (this.clusterWatchers === 1) this.sendTopics('subscribe', ['cluster']);
  }

  /** Stops the cluster updates when no page watches them any more. */
  unwatchCluster() {
    this.clusterWatchers = Math.max(0, this.clusterWatchers - 1);
    if (this.clusterWatchers === 0) this.sendTopics('unsubscribe', ['cluster']);
  }

  /** Starts the alignment updates (`align`); pair with `unwatchAlign`. */
  watchAlign() {
    this.alignWatchers += 1;
    if (this.alignWatchers === 1) this.sendTopics('subscribe', ['align']);
  }

  /** Stops the alignment updates when no page watches them any more. */
  unwatchAlign() {
    this.alignWatchers = Math.max(0, this.alignWatchers - 1);
    if (this.alignWatchers === 0) this.sendTopics('unsubscribe', ['align']);
  }

  /** Starts the nodes updates (`nodes`); pair with `unwatchNodes`. */
  watchNodes() {
    this.nodesWatchers += 1;
    if (this.nodesWatchers === 1) this.sendTopics('subscribe', ['nodes']);
  }

  /** Stops the nodes updates when no page watches them any more. */
  unwatchNodes() {
    this.nodesWatchers = Math.max(0, this.nodesWatchers - 1);
    if (this.nodesWatchers === 0) this.sendTopics('unsubscribe', ['nodes']);
  }

  /** The adapters in config order. */
  get adapters(): AdapterRow[] {
    return this.adapterOrder.map((id) => this.adapterRows[id]).filter((r): r is AdapterRow => r !== undefined);
  }

  /** Starts the adapter list updates (`adapters`); pair with `unwatchAdapters`. */
  watchAdapters() {
    this.adapterListWatchers += 1;
    if (this.adapterListWatchers === 1) this.sendTopics('subscribe', ['adapters']);
  }

  /** Stops the adapter list updates when no page watches them any more. */
  unwatchAdapters() {
    this.adapterListWatchers = Math.max(0, this.adapterListWatchers - 1);
    if (this.adapterListWatchers === 0) this.sendTopics('unsubscribe', ['adapters']);
  }

  /** Starts the per-second detail of an adapter (`adapter:<id>`); pair with `unwatchAdapter`. */
  watchAdapter(id: string) {
    const n = this.watchedAdapters.get(id) ?? 0;
    this.watchedAdapters.set(id, n + 1);
    if (n === 0) this.sendTopics('subscribe', [`adapter:${id}`]);
  }

  /** Stops the detail of an adapter when no page watches it any more. */
  unwatchAdapter(id: string) {
    const n = this.watchedAdapters.get(id) ?? 0;
    if (n <= 1) {
      this.watchedAdapters.delete(id);
      this.sendTopics('unsubscribe', [`adapter:${id}`]);
    } else {
      this.watchedAdapters.set(id, n - 1);
    }
  }

  /** Seeds the detail of an adapter from the first REST load, until the socket delivers. */
  seedAdapterDetail(detail: AdapterDetail) {
    this.applyAdapterDetail(detail);
  }

  /** Seeds the last scan of an adapter from a REST load. */
  seedAdapterScan(scan: AdapterScan) {
    const known = this.adapterScans[scan.adapter];
    if (known && known.scan_id > scan.scan_id) return;
    this.adapterScans = { ...this.adapterScans, [scan.adapter]: scan };
  }

  private applyAdapterDetail(m: AdapterDetail) {
    const { history, events, ...rest } = m;
    this.adapterDetails = { ...this.adapterDetails, [m.id]: { ...rest, history: { ...history, samples: [] }, events: [] } };
    const keep = Math.ceil(ADAPTER_KEEP_S / Math.max(1, history.interval_s));
    const before = this.adapterSamples[m.id] ?? [];
    let samples: AdapterSample[];
    if (history.full) samples = history.samples.slice(-keep);
    else {
      const last = before.length > 0 ? before[before.length - 1].time_ms : 0;
      samples = [...before, ...history.samples.filter((x) => x.time_ms > last)].slice(-keep);
    }
    this.adapterSamples = { ...this.adapterSamples, [m.id]: samples };
    if (events.length > 0) this.mergeAdapterEvents(m.id, events);
  }

  /** Adds events (any order) to the list of an adapter without repeating one already there. */
  private mergeAdapterEvents(id: string, incoming: AdapterEventInfo[]) {
    const known = this.adapterEvents[id] ?? [];
    const seen = new Set(known.map((e) => e.seq));
    const fresh = incoming.filter((e) => !seen.has(e.seq));
    if (fresh.length === 0) return;
    const merged = [...known, ...fresh].sort((a, b) => b.seq - a.seq).slice(0, ADAPTER_EVENTS_KEEP);
    this.adapterEvents = { ...this.adapterEvents, [id]: merged };
  }

  /** Seeds the detail of a multiplex from the first REST load, until the socket delivers. */
  seedMuxDetail(id: string, status: MuxStatus) {
    if (this.muxDetails[id]) return;
    this.muxDetails = { ...this.muxDetails, [id]: status };
  }

  /** Seeds the detail of a stream from the first REST load, until the socket delivers. */
  seedDetail(id: string, status: StreamStatus) {
    if (this.details[id]) return;
    this.details = { ...this.details, [id]: status };
    this.detailAt = { ...this.detailAt, [id]: Date.now() };
  }

  private sendTopics(type: 'subscribe' | 'unsubscribe', topics: string[]) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ type, topics }));
    }
  }

  private onDetail(id: string, status: StreamStatus) {
    const prev = this.details[id];
    const out = status.output_analyzer;
    const before = prev?.output_analyzer;
    const delta = (now: number, then: number | undefined) =>
      then === undefined || now < then ? 0 : now - then;
    const active = status.inputs.find((i) => i.active)?.analyzer;
    const history = pushSample(this.detailHistory[id] ?? emptyHistory(), {
      times: Date.now(),
      outBps: out.bitrate_bps,
      inBps: active?.bitrate_bps ?? 0,
      cc: delta(out.cc_errors, before?.cc_errors),
      pes: delta(
        out.pes_start_errors + out.pes_length_errors,
        before ? before.pes_start_errors + before.pes_length_errors : undefined,
      ),
      pcr: delta(out.pcr_discontinuities, before?.pcr_discontinuities),
      viewers: status.summary.sessions,
    });
    this.detailHistory = { ...this.detailHistory, [id]: history };
    this.details = { ...this.details, [id]: status };
    this.detailAt = { ...this.detailAt, [id]: Date.now() };
  }

  private onEvent(e: StreamEventInfo) {
    const list = this.events[e.stream] ?? [];
    this.events = { ...this.events, [e.stream]: [e, ...list].slice(0, EVENTS_KEEP) };
    // Show a switch right away instead of waiting for the next detail (at most a second).
    const d = this.details[e.stream];
    if (e.kind === 'input_switch' && e.input && d) {
      const input = e.input;
      this.details = {
        ...this.details,
        [e.stream]: {
          ...d,
          inputs: d.inputs.map((i) => ({ ...i, active: i.id === input })),
          backup: { ...d.backup, on_air: input },
        },
      };
    }
  }

  /** Drops a session from the list right away (after the user closed it); the server confirms. */
  removeSession(id: number) {
    this.sessions = this.sessions.filter((s) => s.id !== id);
  }

  /** Loads the closed minutes; called on every (re)connect. */
  async loadHistory() {
    try {
      const data = await api.get<HistoryResponse>(`/history?minutes=${HISTORY_KEEP}`);
      this.history = data.buckets;
      this.historyLoaded = true;
    } catch {
      // Without history the charts show their empty state; the next tick or reconnect retries.
    }
  }

  /** Loads the running config for the per-stream settings. */
  async loadConfig() {
    try {
      const view = await api.get<ConfigView>('/config');
      this.configRaw = view.config;
      this.configWritable = view.writable;
      this.streamConfig = streamsOf(view.config);
      this.muxConfig = muxesOf(view.config);
    } catch {
      // The stream table works without the extra columns.
    }
  }

  private connect() {
    if (!this.started) return;
    this.conn = 'connecting';
    const socket = target.socket();
    const ws = socket.protocols.length > 0 ? new WebSocket(socket.url, socket.protocols) : new WebSocket(socket.url);
    this.ws = ws;
    ws.onopen = () => {
      this.attempt = 0;
      this.conn = 'open';
      this.lastMessageAt = Date.now();
      ws.send(JSON.stringify({ type: 'subscribe', topics: ['streams', 'multiplexes', 'system', 'sessions', 'logs', 'history'] }));
      const details = [
        ...[...this.watched.keys()].map((id) => `stream:${id}`),
        ...[...this.watchedMux.keys()].map((id) => `multiplex:${id}`),
      ];
      if (this.casWatchers > 0) details.push('cas');
      if (this.linkWatchers > 0) details.push('link');
      if (this.clusterWatchers > 0) details.push('cluster');
      if (this.alignWatchers > 0) details.push('align');
      if (this.provisioningWatchers > 0) details.push('provisioning');
      if (this.nodesWatchers > 0) details.push('nodes');
      if (this.adapterListWatchers > 0) details.push('adapters');
      for (const id of this.watchedAdapters.keys()) details.push(`adapter:${id}`);
      if (details.length > 0) ws.send(JSON.stringify({ type: 'subscribe', topics: details }));
      void this.loadHistory();
      void this.loadConfig();
    };
    ws.onmessage = (event) => {
      this.lastMessageAt = Date.now();
      try {
        this.handle(JSON.parse(event.data as string) as ServerMessage);
      } catch (e) {
        console.error('invalid message from the server', e);
      }
    };
    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.conn = 'closed';
      // The server ends the socket when the session ended (logout, expiry, user removed);
      // the upgrade of a reconnect would be refused, so ask who we are first.
      void auth.check().then((status) => {
        if (status === 'login') this.stop();
      });
      const delay = Math.min(BACKOFF_START_MS * 2 ** this.attempt, BACKOFF_MAX_MS);
      this.attempt += 1;
      const jittered = delay + Math.random() * 250;
      this.retryAt = Date.now() + jittered;
      this.retryInSec = Math.ceil(jittered / 1000);
      window.setTimeout(() => this.connect(), jittered);
    };
    ws.onerror = () => ws.close();
  }

  private handle(m: ServerMessage) {
    switch (m.type) {
      case 'hello':
        this.serverVersion = m.version;
        this.clockOffsetMs = m.server_time_ms - Date.now();
        this.config = m.config;
        this.lastRevision = m.config.revision;
        break;
      case 'streams.snapshot': {
        const rows: Record<string, StreamRow> = {};
        const spark: Record<string, number[]> = {};
        for (const r of m.streams) {
          rows[r.id] = { ...r, spark: null };
          spark[r.id] = r.spark ?? [];
        }
        this.rows = rows;
        this.order = m.streams.map((r) => r.id);
        this.spark = spark;
        this.loaded = true;
        break;
      }
      case 'streams.update': {
        for (const id of m.removed) delete this.rows[id];
        for (const r of m.changed) this.rows[r.id] = r;
        if (m.order) this.order = m.order;
        else if (m.removed.length > 0) this.order = this.order.filter((id) => !m.removed.includes(id));
        const spark: Record<string, number[]> = {};
        for (const id of this.order) {
          const row = this.rows[id];
          if (!row) continue;
          const prev = this.spark[id] ?? [];
          const next = prev.length >= SPARK_LEN ? prev.slice(prev.length - SPARK_LEN + 1) : prev.slice();
          next.push(Math.ceil(row.bitrate_bps / 1000));
          spark[id] = next;
        }
        this.spark = spark;
        break;
      }
      case 'multiplexes.snapshot': {
        const rows: Record<string, MuxRow> = {};
        for (const r of m.multiplexes) rows[r.id] = r;
        this.muxRows = rows;
        this.muxOrder = m.multiplexes.map((r) => r.id);
        this.muxLoaded = true;
        break;
      }
      case 'multiplexes.update': {
        for (const id of m.removed) delete this.muxRows[id];
        for (const r of m.changed) this.muxRows[r.id] = r;
        if (m.order) this.muxOrder = m.order;
        else if (m.removed.length > 0) this.muxOrder = this.muxOrder.filter((id) => !m.removed.includes(id));
        break;
      }
      case 'multiplex.detail':
        if (this.watchedMux.has(m.multiplex)) this.muxDetails = { ...this.muxDetails, [m.multiplex]: m.status };
        break;
      case 'multiplex.psi':
        this.muxPsi = { ...this.muxPsi, [m.multiplex]: m.tree ?? null };
        break;
      case 'stream.detail':
        if (this.watched.has(m.stream)) this.onDetail(m.stream, m.status);
        break;
      case 'stream.psi': {
        const sides = { ...(this.psi[m.stream] ?? {}) };
        sides[m.input ?? OUT_SIDE] = m.tree ?? null;
        this.psi = { ...this.psi, [m.stream]: sides };
        break;
      }
      case 'stream.tr101290': {
        const sides = { ...(this.tr101290[m.stream] ?? {}) };
        sides[m.input ?? OUT_SIDE] = m.report ?? null;
        this.tr101290 = { ...this.tr101290, [m.stream]: sides };
        break;
      }
      case 'stream.event':
        this.onEvent(m);
        break;
      case 'stream.preview': {
        const known = this.previews[m.stream];
        if (!known || m.time_ms >= known.time_ms) {
          this.previews = { ...this.previews, [m.stream]: { etag: m.etag, time_ms: m.time_ms } };
        }
        break;
      }
      case 'sessions.snapshot':
        this.sessions = m.sessions;
        this.sessionsLoaded = true;
        break;
      case 'sessions.update': {
        const byId = new Map<number, SessionInfo>(this.sessions.map((s) => [s.id, s]));
        for (const id of m.removed) byId.delete(id);
        for (const s of m.added) byId.set(s.id, s);
        for (const s of m.updated) byId.set(s.id, s);
        this.sessions = [...byId.values()].sort((a, b) => a.id - b.id);
        break;
      }
      case 'system.stats':
        this.system = m;
        this.cpuHistory = [...this.cpuHistory.slice(-(SPARK_LEN - 1)), m.cpu_percent ?? 0];
        break;
      case 'history.tick': {
        const last = this.history[this.history.length - 1];
        if (!last || m.ts_ms > last.ts_ms) {
          this.history = [...this.history, m].slice(-HISTORY_KEEP);
        }
        break;
      }
      case 'log':
        this.logDropped += m.dropped;
        if (m.backlog) {
          this.logs = m.lines.slice(-LOG_KEEP);
          this.logDropped = 0;
        }
        else if (m.lines.length > 0) this.logs = [...this.logs, ...m.lines].slice(-LOG_KEEP);
        break;
      case 'config.changed': {
        this.config = { valid: true, revision: m.revision, problems: [], rejected_revision: null };
        this.configChange = {
          seq: this.configChange.seq + 1,
          revision: m.revision,
          source: m.source,
          streams: m.streams,
          multiplexes: m.multiplexes ?? [],
        };
        void this.loadConfig();
        if (m.revision !== this.lastRevision) {
          this.lastRevision = m.revision;
          const changed = [...m.streams, ...(m.multiplexes ?? [])];
          const streams = changed.length > 0 ? `: ${changed.join(', ')}` : '';
          toasts.show('ok', `Config reloaded (${shortRevision(m.revision)})${streams}`);
        }
        break;
      }
      case 'config.invalid':
        this.config = {
          valid: false,
          revision: this.config?.revision ?? this.lastRevision,
          rejected_revision: m.revision ?? null,
          problems: m.problems,
        };
        toasts.show('bad', 'The config file is invalid. The previous config stays active.', 9000);
        break;
      case 'cas.snapshot':
      case 'cas.update':
        this.softcams = m.softcams;
        this.casSystems = m.systems ?? [];
        this.softcamsLoaded = true;
        break;
      case 'link.snapshot':
      case 'link.update': {
        // Latest wins: the message is the whole state, never a delta.
        const { type: _type, ...overview } = m;
        this.link = overview as LinkOverview;
        break;
      }
      case 'provisioning.changed':
        this.provisioningRevision = m.revision;
        break;
      case 'cluster.snapshot':
      case 'cluster.update': {
        // Latest wins: the message is the whole state, never a delta.
        const { type: _type, ...state } = m;
        this.cluster = state as ClusterLive;
        break;
      }
      case 'align.snapshot':
      case 'align.update': {
        // Latest wins: the message is the whole state, never a delta.
        const { type: _type, ...state } = m;
        this.align = state as ClusterAlign;
        break;
      }
      case 'nodes.snapshot':
      case 'nodes.update': {
        // Latest wins: the message is the whole state, never a delta.
        const { type: _type, ...state } = m;
        this.nodes = state as NodesOverview;
        break;
      }
      case 'adapters.snapshot': {
        const rows: Record<string, AdapterRow> = {};
        for (const r of m.adapters) rows[r.id] = r;
        this.adapterRows = rows;
        this.adapterOrder = m.adapters.map((r) => r.id);
        this.adaptersLoaded = true;
        break;
      }
      case 'adapters.update': {
        const rows = { ...this.adapterRows };
        for (const id of m.removed) delete rows[id];
        const order = this.adapterOrder.filter((id) => !m.removed.includes(id));
        for (const r of m.changed) {
          if (!(r.id in rows)) order.push(r.id);
          rows[r.id] = r;
        }
        this.adapterRows = rows;
        this.adapterOrder = order;
        break;
      }
      case 'adapter.detail':
        if (this.watchedAdapters.has(m.id)) this.applyAdapterDetail(m);
        break;
      case 'adapter.event':
        this.mergeAdapterEvents(m.adapter, [m]);
        break;
      case 'adapter.scan':
        this.adapterScans = { ...this.adapterScans, [m.adapter]: m };
        break;
      case 'error':
        if (m.code === 'cas_unavailable') this.softcamsLoaded = true;
        if (m.code === 'adapters_unavailable') this.adaptersLoaded = true;
        console.warn('server error', m.code, m.message);
        break;
      case 'pong':
        break;
    }
  }
}

export const live = new LiveState();
