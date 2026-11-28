// The live state of the dashboard: one WebSocket to /api/v1/ws, kept open with automatic
// reconnects (exponential backoff). Pages read from `live`; nothing else talks to the socket.

import type {
  ConfigStatus,
  ConfigView,
  HistoryBucket,
  HistoryResponse,
  LogLine,
  ServerMessage,
  SessionInfo,
  StreamRow,
  SystemStats,
} from './api-types';
import { auth } from './auth.svelte';
import { api } from './api';
import { shortRevision } from './format';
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
  /** The running config as the server sent it (secrets redacted). */
  configRaw = $state.raw<unknown>(null);
  /** True once the first snapshot arrived. */
  loaded = $state(false);
  /** All client sessions, oldest first; replaced as a whole when something changes. */
  sessions = $state.raw<SessionInfo[]>([]);
  /** True once the first sessions snapshot arrived. */
  sessionsLoaded = $state(false);
  /** Server clock minus browser clock in milliseconds, so session durations count up here. */
  clockOffsetMs = $state(0);

  private ws: WebSocket | null = null;
  private attempt = 0;
  private retryAt = 0;
  private started = false;
  private ticking = false;
  private lastRevision = '';

  /** The streams in config order. */
  get streams(): StreamRow[] {
    return this.order.map((id) => this.rows[id]).filter((r): r is StreamRow => r !== undefined);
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
      this.streamConfig = streamsOf(view.config);
    } catch {
      // The stream table works without the extra columns.
    }
  }

  private connect() {
    if (!this.started) return;
    this.conn = 'connecting';
    const scheme = window.location.protocol === 'https:' ? 'wss' : 'ws';
    const ws = new WebSocket(`${scheme}://${window.location.host}/api/v1/ws`);
    this.ws = ws;
    ws.onopen = () => {
      this.attempt = 0;
      this.conn = 'open';
      this.lastMessageAt = Date.now();
      ws.send(JSON.stringify({ type: 'subscribe', topics: ['streams', 'system', 'sessions', 'logs', 'history'] }));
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
        void this.loadConfig();
        if (m.revision !== this.lastRevision) {
          this.lastRevision = m.revision;
          const streams = m.streams.length > 0 ? `: ${m.streams.join(', ')}` : '';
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
      case 'error':
        console.warn('server error', m.code, m.message);
        break;
      case 'pong':
        break;
    }
  }
}

export const live = new LiveState();
