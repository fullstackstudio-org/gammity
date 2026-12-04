// Tiny hash router: the route is the part after "#/". `#/streams/<id>` is the page of a stream,
// `#/streams/<id>/<tab>` one of its tabs; `#/multiplexes/<id>` and `#/adapters/<id>` are the pages
// of a multiplex and an adapter, with tabs the same way. The settings are edited on these pages;
// `#/streams/+new` (and the same for multiplexes and adapters) is the page in "create" mode,
// whose tab is `?tab=`. The old `/edit` addresses redirect to the page.

import { NODES_CLUSTER_TABS, parseSettingsPath, redirectLegacy, settingsHref, type NodesTab } from './nav';
export { epgSourceHref, newEpgSourceHref, epgSourceOf } from './nav';
import type { SectionKey } from './settings';

/** The tabs of the Cluster page (`#/cluster/<tab>`). */
export const CLUSTER_TABS = ['nodes', 'topology', 'jobs', 'dvr', 'balancer', 'link', 'shared', 'settings'] as const;

export interface Route {
  path: string;
  label: string;
  icon: string;
  /** Only administrators see the page in the menu. */
  admin?: boolean;
  /** Not in the header: a page that belongs to the Settings area. */
  hidden?: boolean;
}

export const routes: Route[] = [
  { path: '/overview', label: 'Overview', icon: 'overview' },
  { path: '/streams', label: 'Streams', icon: 'streams' },
  { path: '/multiplexes', label: 'Multiplexes', icon: 'multiplex' },
  { path: '/transcoders', label: 'Transcoded streams', icon: 'transcoder' },
  { path: '/media', label: 'Media', icon: 'film' },
  { path: '/adapters', label: 'DVB', icon: 'adapter' },
  { path: '/sessions', label: 'Sessions', icon: 'sessions' },
  { path: '/epg', label: 'EPG', icon: 'epg' },
  { path: '/mosaic', label: 'Mosaic', icon: 'grid' },
  { path: '/logs', label: 'Logs', icon: 'logs' },
  { path: '/nodes', label: 'Nodes', icon: 'cluster' },
  { path: '/cluster', label: 'Cluster', icon: 'cluster', hidden: true },
  { path: '/settings', label: 'Settings', icon: 'gear', hidden: true },
  { path: '/servers', label: 'All servers', icon: 'system', hidden: true },
];

export { settingsHref };

export type StreamTab = 'overview' | 'inputs' | 'processing' | 'transcoding' | 'dvr' | 'outputs' | 'cluster' | 'settings' | 'analysis' | 'sessions';

/** `settings`: the tab holds settings (it shows the unsaved-changes dot and problem counts). */
export const streamTabs: { key: StreamTab; label: string; settings?: boolean }[] = [
  { key: 'overview', label: 'Overview' },
  { key: 'inputs', label: 'Inputs', settings: true },
  { key: 'processing', label: 'Processing', settings: true },
  { key: 'transcoding', label: 'Transcoding', settings: true },
  { key: 'dvr', label: 'DVR', settings: true },
  { key: 'outputs', label: 'Outputs', settings: true },
  { key: 'cluster', label: 'Cluster', settings: true },
  { key: 'settings', label: 'Settings', settings: true },
  { key: 'analysis', label: 'Analysis' },
  { key: 'sessions', label: 'Sessions' },
];

/**
 * The tabs of the stream page before the redesign and where their content lives now: the guide
 * and the other stream-level settings are in Settings, "who may watch" in Outputs,
 * scrambling in Processing, the archive (and the recording settings) in DVR and the log in
 * Analysis (its Log view).
 */
export const MOVED_STREAM_TABS: Record<string, { tab: StreamTab; view?: string }> = {
  epg: { tab: 'settings' },
  access: { tab: 'outputs' },
  cas: { tab: 'processing' },
  archive: { tab: 'dvr' },
  logs: { tab: 'analysis', view: 'log' },
  advanced: { tab: 'settings' },
  config: { tab: 'settings' },
};

export type MuxTab = 'overview' | 'services' | 'delivery' | 'outputs' | 'access' | 'sessions' | 'analysis';

export const muxTabs: { key: MuxTab; label: string; settings?: boolean }[] = [
  { key: 'overview', label: 'Overview', settings: true },
  { key: 'services', label: 'Services', settings: true },
  { key: 'delivery', label: 'Delivery & SI', settings: true },
  { key: 'outputs', label: 'Outputs', settings: true },
  { key: 'access', label: 'Access', settings: true },
  { key: 'sessions', label: 'Sessions' },
  { key: 'analysis', label: 'Analysis' },
];

/** The tabs of the sessions page: who is watching now, and the viewing statistics. */
export type SessionsTab = 'live' | 'statistics';

export const sessionsTabs: { key: SessionsTab; label: string }[] = [
  { key: 'live', label: 'Live' },
  { key: 'statistics', label: 'Statistics' },
];

export function sessionsHref(tab: SessionsTab): string {
  return tab === 'statistics' ? '#/sessions/statistics' : '#/sessions';
}

export type AdapterTab = 'overview' | 'tuning' | 'services' | 'filters' | 'ci' | 'events' | 'advanced';

export const adapterTabs: { key: AdapterTab; label: string; settings?: boolean }[] = [
  { key: 'overview', label: 'Overview', settings: true },
  { key: 'tuning', label: 'Reception', settings: true },
  { key: 'services', label: 'Services' },
  { key: 'filters', label: 'Filters', settings: true },
  { key: 'ci', label: 'CI & descrambling', settings: true },
  { key: 'events', label: 'Events' },
  { key: 'advanced', label: 'Advanced' },
];

/** What the transcoders section shows: the live list, the profiles or one transcoder. */
export type TranscodersView = 'live' | 'profiles' | 'detail';

export type TranscoderTab = 'overview' | 'settings' | 'overlays' | 'logs';

export const transcoderTabs: { key: TranscoderTab; label: string }[] = [
  { key: 'overview', label: 'Overview' },
  { key: 'settings', label: 'Settings' },
  { key: 'overlays', label: 'Logo and text' },
  { key: 'logs', label: 'ffmpeg log' },
];

/** What the adapters section shows: the list, the devices, one adapter, a new one or its scan wizard. */
export type AdapterView = 'list' | 'devices' | 'scans' | 'detail' | 'new' | 'scan';

const fallback = routes[0];
const STREAM_PREFIX = '/streams/';
const MUX_PREFIX = '/multiplexes/';
const ADAPTER_PREFIX = '/adapters/';
const TRANSCODER_PREFIX = '/transcoders/';
const MEDIA_PREFIX = '/media/';

/** Marks the bulk editor of streams (`#/streams/+bulk?ids=a,b`); `+` cannot appear in an id. */
const BULK = '+bulk';
/** A selection longer than this (as address text) is kept in the shared selection only. */
const BULK_ADDRESS_LIMIT = 1500;

/** A page in create mode: a new entity, optionally a copy of `from`. */
export interface Creating {
  from: string | null;
}

interface Location {
  path: string;
  /** Stream id on the stream page. */
  streamId: string | null;
  tab: StreamTab;
  /** The view inside a tab (`?view=log` on Analysis). */
  streamView: string | null;
  creating: Creating | null;
  /** The bulk editor of streams is open; `bulkIds` is the selection the address names (null: the shared selection). */
  bulk: boolean;
  bulkIds: string[] | null;
  /** Multiplex id on the multiplex page. */
  muxId: string | null;
  muxTab: MuxTab;
  muxCreating: Creating | null;
  /** Adapter id on the adapter pages. */
  adapterId: string | null;
  adapterView: AdapterView;
  adapterTab: AdapterTab;
  /** `#/adapters/<id>/scan?saved=<key>`: the saved scan result the wizard opens on. */
  savedScan: string | null;
  settingsSub: string | null;
  /** The tab of the Cluster page the address names (null: the page picks). */
  clusterTab: string | null;
  /** The cluster tab of the Nodes page the address names (`#/nodes/<tab>`); null on the list. */
  nodesTab: NodesTab | null;
  /** `#/nodes/<id>`: the node whose page the address names (the page itself comes with the node page); null otherwise. */
  nodeId: string | null;
  sessionsTab: SessionsTab;
  settingsSection: SectionKey;
  transcodersView: TranscodersView;
  transcoderId: string | null;
  transcoderTab: TranscoderTab;
  /** The media item whose page the address names (`#/media/<id>`); null on the library. */
  mediaId: string | null;
}

/** Marks the "new" page of a stream, multiplex or adapter; `+` cannot appear in an id. */
const NEW = '+new';
const DEVICES = '+devices';
const SCANS = '+scans';

function pick<K extends string>(list: { key: K }[], key: string | null | undefined): K {
  return (list.find((t) => t.key === key)?.key ?? list[0].key) as K;
}

function current(): Location {
  const raw = window.location.hash.replace(/^#/, '');
  const [pathPart, queryPart = ''] = raw.split('?');
  let path = raw.startsWith('/') ? pathPart : '';
  const query = new URLSearchParams(queryPart);
  // Pages and settings that moved (the navigation overhaul, Logs): the old address redirects.
  const moved = redirectLegacy(path);
  if (moved) {
    path = moved;
    window.history.replaceState(null, '', `#${path}${queryPart ? `?${queryPart}` : ''}`);
  }
  // The separate editors are gone: their addresses open the page of the entity.
  const edit = path.match(/^(\/(?:streams|multiplexes|adapters)\/[^/]+)\/edit$/);
  if (edit) {
    path = edit[1];
    window.history.replaceState(null, '', `#${path}`);
  }
  const base: Location = {
    path: fallback.path,
    streamId: null,
    tab: 'overview',
    streamView: null,
    creating: null,
    bulk: false,
    bulkIds: null,
    muxId: null,
    muxTab: 'overview',
    muxCreating: null,
    adapterId: null,
    adapterView: 'list',
    adapterTab: 'overview',
    savedScan: null,
    settingsSub: null,
    clusterTab: null,
    nodesTab: null,
    nodeId: null,
    sessionsTab: 'live',
    settingsSection: 'general',
    transcodersView: 'live',
    transcoderId: null,
    transcoderTab: 'overview',
    mediaId: null,
  };
  if (path === '/transcoders' || path.startsWith(TRANSCODER_PREFIX)) {
    const [first, tab] = path.slice(TRANSCODER_PREFIX.length).split('/');
    const here = { ...base, path: '/transcoders' };
    if (first === 'profiles') return { ...here, transcodersView: 'profiles' };
    if (!first) return here;
    return { ...here, transcodersView: 'detail', transcoderId: decodeURIComponent(first), transcoderTab: pick(transcoderTabs, tab) };
  }
  if (path.startsWith(MEDIA_PREFIX) && path.length > MEDIA_PREFIX.length) {
    return { ...base, path: '/media', mediaId: decodeURIComponent(path.slice(MEDIA_PREFIX.length).split('/')[0]) };
  }
  if (path === '/nodes' || path.startsWith('/nodes/')) {
    const second = path.split('/')[2] ?? '';
    // A cluster tab wins over a node of the same id; the node page has `#/nodes/<id>`.
    if ((NODES_CLUSTER_TABS as readonly string[]).includes(second)) return { ...base, path: '/nodes', nodesTab: second as NodesTab };
    return { ...base, path: '/nodes', nodeId: second !== '' ? decodeURIComponent(second) : null };
  }
  if (path === '/cluster' || path.startsWith('/cluster/')) {
    const tab = path.split('/')[2] ?? null;
    return { ...base, path: '/cluster', clusterTab: tab !== null && (CLUSTER_TABS as readonly string[]).includes(tab) ? tab : null };
  }
  if (path === '/settings' || path.startsWith('/settings/')) {
    const { section, sub } = parseSettingsPath(path);
    return { ...base, path: '/settings', settingsSection: section, settingsSub: sub };
  }
  // Component stories for design work: not in the menu, App.svelte shows it to administrators only.
  if (path === '/dev/components') return { ...base, path: '/dev' };
  if (path === '/sessions/statistics') return { ...base, path: '/sessions', sessionsTab: 'statistics' };
  if (path.startsWith(STREAM_PREFIX) && path.length > STREAM_PREFIX.length) {
    const [id, tab] = path.slice(STREAM_PREFIX.length).split('/');
    if (id === NEW) {
      const from = tab ? decodeURIComponent(tab) : null;
      return { ...base, path: '/streams', creating: { from } };
    }
    if (id === BULK) {
      const ids = query.get('ids');
      return { ...base, path: '/streams', bulk: true, bulkIds: ids ? ids.split(',').filter(Boolean) : null };
    }
    // The tabs that were folded into the six: their addresses open the new home.
    const moved = tab ? MOVED_STREAM_TABS[tab] : undefined;
    if (moved) {
      const there = `#${STREAM_PREFIX}${id}${moved.tab === 'overview' ? '' : `/${moved.tab}`}${moved.view ? `?view=${moved.view}` : ''}`;
      window.history.replaceState(null, '', there);
      return { ...base, path: '/streams', streamId: decodeURIComponent(id), tab: moved.tab, streamView: moved.view ?? null };
    }
    return { ...base, path: '/streams', streamId: decodeURIComponent(id), tab: pick(streamTabs, tab), streamView: query.get('view') };
  }
  if (path.startsWith(MUX_PREFIX) && path.length > MUX_PREFIX.length) {
    const [id, rest] = path.slice(MUX_PREFIX.length).split('/');
    if (id === NEW) {
      const from = rest ? decodeURIComponent(rest) : null;
      return { ...base, path: '/multiplexes', muxCreating: { from }, muxTab: pick(muxTabs.filter((t) => t.settings), query.get('tab')) };
    }
    return { ...base, path: '/multiplexes', muxId: decodeURIComponent(id), muxTab: pick(muxTabs, rest) };
  }
  if (path.startsWith(ADAPTER_PREFIX) && path.length > ADAPTER_PREFIX.length) {
    const [id, rest] = path.slice(ADAPTER_PREFIX.length).split('/');
    const adapters = { ...base, path: '/adapters' };
    if (id === NEW) return { ...adapters, adapterView: 'new', adapterTab: pick(adapterTabs.filter((t) => t.settings), query.get('tab')) };
    if (id === DEVICES) return { ...adapters, adapterView: 'devices' };
    if (id === SCANS) return { ...adapters, adapterView: 'scans' };
    const adapterId = decodeURIComponent(id);
    if (rest === 'scan') return { ...adapters, adapterId, adapterView: 'scan', savedScan: query.get('saved') };
    return { ...adapters, adapterId, adapterView: 'detail', adapterTab: pick(adapterTabs, rest) };
  }
  return { ...base, path: routes.some((r) => r.path === path) ? path : fallback.path };
}

/**
 * Asked before the page changes, with the new address: false keeps the page (a form with unsaved
 * changes asks first). The page that set it removes it when it goes away.
 */
type LeaveGuard = (next: string) => boolean;

class RouterState {
  path = $state(fallback.path);
  streamId = $state<string | null>(null);
  tab = $state<StreamTab>('overview');
  streamView = $state<string | null>(null);
  creating = $state<Creating | null>(null);
  bulk = $state(false);
  bulkIds = $state.raw<string[] | null>(null);
  muxId = $state<string | null>(null);
  muxTab = $state<MuxTab>('overview');
  muxCreating = $state<Creating | null>(null);
  adapterId = $state<string | null>(null);
  adapterView = $state<AdapterView>('list');
  adapterTab = $state<AdapterTab>('overview');
  savedScan = $state<string | null>(null);
  settingsSub = $state<string | null>(null);
  clusterTab = $state<string | null>(null);
  nodesTab = $state<NodesTab | null>(null);
  nodeId = $state<string | null>(null);
  sessionsTab = $state<SessionsTab>('live');
  settingsSection = $state<SectionKey>('general');
  transcodersView = $state<TranscodersView>('live');
  transcoderId = $state<string | null>(null);
  transcoderTab = $state<TranscoderTab>('overview');
  mediaId = $state<string | null>(null);

  private guard: LeaveGuard | null = null;
  private last = window.location.hash;

  constructor() {
    this.apply(current());
    window.addEventListener('hashchange', () => {
      const next = window.location.hash;
      if (this.guard && !this.guard(next)) {
        // Stay: put the old address back without reacting to it.
        window.history.replaceState(null, '', this.last || '#/');
        return;
      }
      this.last = next;
      this.apply(current());
    });
  }

  private apply(here: Location) {
    this.path = here.path;
    this.streamId = here.streamId;
    this.tab = here.tab;
    this.streamView = here.streamView;
    this.creating = here.creating;
    this.bulk = here.bulk;
    this.bulkIds = here.bulkIds;
    this.muxId = here.muxId;
    this.muxTab = here.muxTab;
    this.muxCreating = here.muxCreating;
    this.adapterId = here.adapterId;
    this.adapterView = here.adapterView;
    this.adapterTab = here.adapterTab;
    this.savedScan = here.savedScan;
    this.settingsSub = here.settingsSub;
    this.clusterTab = here.clusterTab;
    this.nodesTab = here.nodesTab;
    this.nodeId = here.nodeId;
    this.sessionsTab = here.sessionsTab;
    this.settingsSection = here.settingsSection;
    this.transcodersView = here.transcodersView;
    this.transcoderId = here.transcoderId;
    this.transcoderTab = here.transcoderTab;
    this.mediaId = here.mediaId;
  }

  /** Sets the question asked before leaving the page; returns the function that removes it. */
  guardLeave(guard: LeaveGuard): () => void {
    this.guard = guard;
    return () => {
      if (this.guard === guard) this.guard = null;
    };
  }

  get route(): Route {
    return routes.find((r) => r.path === this.path) ?? fallback;
  }
}

export const router = new RouterState();

export function streamHref(id: string, tab?: StreamTab, view?: string): string {
  const suffix = tab && tab !== 'overview' ? `/${tab}` : '';
  return `#${STREAM_PREFIX}${encodeURIComponent(id)}${suffix}${view ? `?view=${view}` : ''}`;
}

/** The page in create mode for a new stream, optionally starting from a copy of another one. */
export function newStreamHref(from?: string): string {
  return `#${STREAM_PREFIX}${NEW}${from ? `/${encodeURIComponent(from)}` : ''}`;
}

/**
 * The bulk editor of streams for these ids. The ids are in the address (so the page can be
 * bookmarked and sent); a selection that would make the address too long is left out and the page
 * reads the shared selection instead.
 */
export function bulkStreamsHref(ids: string[]): string {
  const list = ids.map(encodeURIComponent).join(',');
  return `#${STREAM_PREFIX}${BULK}${list.length > 0 && list.length <= BULK_ADDRESS_LIMIT ? `?ids=${list}` : ''}`;
}

/** The address of the bulk editor with its selection, without reacting to the change (a removed row). */
export function replaceBulkIds(ids: string[]): void {
  window.history.replaceState(null, '', bulkStreamsHref(ids));
}

/** Softcams and CA systems live in Settings > DVB & CAS now. */
export function casHref(_tab?: 'softcams' | 'systems'): string {
  return settingsHref('dvb');
}

/** The page of a multiplex, optionally on one of its tabs. */
export function muxHref(id: string, tab?: MuxTab): string {
  const suffix = tab && tab !== 'overview' ? `/${tab}` : '';
  return `#${MUX_PREFIX}${encodeURIComponent(id)}${suffix}`;
}

/** The page in create mode for a new multiplex, optionally starting from a copy of another one. */
export function newMuxHref(from?: string, tab?: MuxTab): string {
  return `#${MUX_PREFIX}${NEW}${from ? `/${encodeURIComponent(from)}` : ''}${tab && tab !== 'overview' ? `?tab=${tab}` : ''}`;
}

/** The page of a DVB adapter, optionally on one of its tabs. */
export function adapterHref(id: string, tab?: AdapterTab): string {
  const suffix = tab && tab !== 'overview' ? `/${tab}` : '';
  return `#${ADAPTER_PREFIX}${encodeURIComponent(id)}${suffix}`;
}

/** The page in create mode for a new adapter. */
export function newAdapterHref(tab?: AdapterTab): string {
  return `#${ADAPTER_PREFIX}${NEW}${tab && tab !== 'overview' ? `?tab=${tab}` : ''}`;
}

/** The scan wizard of an adapter, optionally on a saved scan result. */
export function adapterScanHref(id: string, saved?: string): string {
  return `#${ADAPTER_PREFIX}${encodeURIComponent(id)}/scan${saved ? `?saved=${encodeURIComponent(saved)}` : ''}`;
}

/** The saved scan results of the DVB page. */
export function adapterScansHref(): string {
  return `#${ADAPTER_PREFIX}${SCANS}`;
}

/** The list of the DVB devices of this machine. */
export function adapterDevicesHref(): string {
  return `#${ADAPTER_PREFIX}${DEVICES}`;
}

/** The transcoders page: the live list (no argument) or the profiles. */
export function transcodersHref(view?: 'profiles'): string {
  return view ? `#${TRANSCODER_PREFIX}${view}` : '#/transcoders';
}

/** The page of one transcoder, optionally on one of its tabs. */
export function transcoderHref(id: string, tab?: TranscoderTab): string {
  const suffix = tab && tab !== 'overview' ? `/${tab}` : '';
  return `#${TRANSCODER_PREFIX}${encodeURIComponent(id)}${suffix}`;
}

/** The page of one media item (an original, with its variants). */
export function mediaHref(id: string): string {
  return `#${MEDIA_PREFIX}${encodeURIComponent(id)}`;
}
