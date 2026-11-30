// Tiny hash router: the route is the part after "#/". `#/streams/<id>` is the page of a stream,
// `#/streams/<id>/<tab>` one of its tabs; `#/multiplexes/<id>` and `#/adapters/<id>` are the pages
// of a multiplex and an adapter, with tabs the same way. The settings are edited on these pages;
// `#/streams/+new` (and the same for multiplexes and adapters) is the page in "create" mode,
// whose tab is `?tab=`. The old `/edit` addresses redirect to the page.

import { sectionOf, type SectionKey } from './settings';

export interface Route {
  path: string;
  label: string;
  icon: string;
  /** Only administrators see the page in the menu. */
  admin?: boolean;
  /** Not in the menu: reached from the server switcher (when `ui.servers` lists servers). */
  servers?: boolean;
  /** Not in the header: a page that belongs to the Settings area. */
  hidden?: boolean;
}

export const routes: Route[] = [
  { path: '/streams', label: 'Streams', icon: 'streams' },
  { path: '/overview', label: 'Overview', icon: 'overview' },
  { path: '/sessions', label: 'Sessions', icon: 'sessions' },
  { path: '/multiplexes', label: 'Multiplexes', icon: 'multiplex' },
  { path: '/transcoders', label: 'Transcoders', icon: 'streams' },
  { path: '/adapters', label: 'Adapters', icon: 'adapter' },
  { path: '/mosaic', label: 'Mosaic', icon: 'grid' },
  { path: '/epg', label: 'EPG', icon: 'epg' },
  { path: '/logs', label: 'Logs', icon: 'logs' },
  { path: '/settings', label: 'Settings', icon: 'gear', hidden: true },
  // The live state of softcams and CA systems; its settings sit in Config > Integrations.
  { path: '/cas', label: 'Conditional access', icon: 'key', hidden: true },
  { path: '/servers', label: 'All servers', icon: 'system', servers: true },
];

/** Pages that moved into Settings; their old addresses still work. */
const LEGACY: Record<string, SectionKey> = {
  '/users': 'users',
  '/config': 'json',
  '/system': 'system',
};

export function settingsHref(key: SectionKey): string {
  return `#/settings/${key}`;
}


export type StreamTab =
  | 'overview'
  | 'inputs'
  | 'processing'
  | 'outputs'
  | 'epg'
  | 'access'
  | 'cas'
  | 'dvr'
  | 'analysis'
  | 'sessions'
  | 'logs'
  | 'advanced';

/** `settings`: the tab holds settings, so it also shows in create mode. */
export const streamTabs: { key: StreamTab; label: string; settings?: boolean }[] = [
  { key: 'overview', label: 'Overview', settings: true },
  { key: 'inputs', label: 'Input', settings: true },
  { key: 'processing', label: 'Processing', settings: true },
  { key: 'outputs', label: 'Output', settings: true },
  { key: 'epg', label: 'EPG', settings: true },
  { key: 'access', label: 'Auth', settings: true },
  { key: 'cas', label: 'CAS', settings: true },
  { key: 'dvr', label: 'DVR', settings: true },
  { key: 'analysis', label: 'Analysis' },
  { key: 'sessions', label: 'Play sessions' },
  { key: 'logs', label: 'Logs' },
  { key: 'advanced', label: 'Advanced' },
];

export type MuxTab = 'overview' | 'services' | 'delivery' | 'outputs' | 'access' | 'sessions' | 'analysis' | 'advanced';

export const muxTabs: { key: MuxTab; label: string; settings?: boolean }[] = [
  { key: 'overview', label: 'Overview', settings: true },
  { key: 'services', label: 'Services', settings: true },
  { key: 'delivery', label: 'Delivery & SI', settings: true },
  { key: 'outputs', label: 'Outputs', settings: true },
  { key: 'access', label: 'Access', settings: true },
  { key: 'sessions', label: 'Sessions' },
  { key: 'analysis', label: 'Analysis' },
  { key: 'advanced', label: 'Advanced' },
];

/** The tabs of the conditional access page. `/softcams` is the old address of the first one. */
export type CasTab = 'softcams' | 'systems';

export const casTabs: { key: CasTab; label: string }[] = [
  { key: 'softcams', label: 'Softcams' },
  { key: 'systems', label: 'CA systems' },
];

/** The tabs of the sessions page: who is watching now, and the viewing statistics. */
export type SessionsTab = 'live' | 'statistics';

export const sessionsTabs: { key: SessionsTab; label: string }[] = [
  { key: 'live', label: 'Live sessions' },
  { key: 'statistics', label: 'Statistics' },
];

export function sessionsHref(tab: SessionsTab): string {
  return tab === 'statistics' ? '#/sessions/statistics' : '#/sessions';
}

export type AdapterTab = 'overview' | 'tuning' | 'services' | 'filters' | 'ci' | 'events' | 'advanced';

export const adapterTabs: { key: AdapterTab; label: string; settings?: boolean }[] = [
  { key: 'overview', label: 'Overview', settings: true },
  { key: 'tuning', label: 'Tuning', settings: true },
  { key: 'services', label: 'Services' },
  { key: 'filters', label: 'Filters', settings: true },
  { key: 'ci', label: 'CI & descrambling', settings: true },
  { key: 'events', label: 'Events' },
  { key: 'advanced', label: 'Advanced' },
];

/** What the transcoders section shows: the live list, the profiles, the probed capabilities or one transcoder. */
export type TranscodersView = 'live' | 'profiles' | 'capabilities' | 'detail';

export type TranscoderTab = 'overview' | 'settings' | 'overlays' | 'logs';

export const transcoderTabs: { key: TranscoderTab; label: string }[] = [
  { key: 'overview', label: 'Overview' },
  { key: 'settings', label: 'Settings' },
  { key: 'overlays', label: 'Logo and text' },
  { key: 'logs', label: 'ffmpeg log' },
];

/** What the adapters section shows: the list, the devices, one adapter, a new one or its scan wizard. */
export type AdapterView = 'list' | 'devices' | 'detail' | 'new' | 'scan';

const fallback = routes[0];
const STREAM_PREFIX = '/streams/';
const MUX_PREFIX = '/multiplexes/';
const ADAPTER_PREFIX = '/adapters/';
const TRANSCODER_PREFIX = '/transcoders/';

/** A page in create mode: a new entity, optionally a copy of `from`. */
export interface Creating {
  from: string | null;
}

interface Location {
  path: string;
  /** Stream id on the stream page. */
  streamId: string | null;
  tab: StreamTab;
  creating: Creating | null;
  /** Multiplex id on the multiplex page. */
  muxId: string | null;
  muxTab: MuxTab;
  muxCreating: Creating | null;
  /** Adapter id on the adapter pages. */
  adapterId: string | null;
  adapterView: AdapterView;
  adapterTab: AdapterTab;
  casTab: CasTab;
  sessionsTab: SessionsTab;
  settingsSection: SectionKey;
  transcodersView: TranscodersView;
  transcoderId: string | null;
  transcoderTab: TranscoderTab;
}

/** Marks the "new" page of a stream, multiplex or adapter; `+` cannot appear in an id. */
const NEW = '+new';
const DEVICES = '+devices';

function pick<K extends string>(list: { key: K }[], key: string | null | undefined): K {
  return (list.find((t) => t.key === key)?.key ?? list[0].key) as K;
}

function current(): Location {
  const raw = window.location.hash.replace(/^#/, '');
  const [pathPart, queryPart = ''] = raw.split('?');
  let path = raw.startsWith('/') ? pathPart : '';
  const query = new URLSearchParams(queryPart);
  // Logs sat in Settings for a while; it is a page of its own again.
  if (path === '/settings/logs') {
    path = '/logs';
    window.history.replaceState(null, '', `#${path}`);
  }
  if (LEGACY[path]) {
    path = `/settings/${LEGACY[path]}`;
    window.history.replaceState(null, '', `#${path}`);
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
    creating: null,
    muxId: null,
    muxTab: 'overview',
    muxCreating: null,
    adapterId: null,
    adapterView: 'list',
    adapterTab: 'overview',
    casTab: 'softcams',
    sessionsTab: 'live',
    settingsSection: 'general',
    transcodersView: 'live',
    transcoderId: null,
    transcoderTab: 'overview',
  };
  if (path === '/transcoders' || path.startsWith(TRANSCODER_PREFIX)) {
    const [first, tab] = path.slice(TRANSCODER_PREFIX.length).split('/');
    const here = { ...base, path: '/transcoders' };
    if (first === 'profiles') return { ...here, transcodersView: 'profiles' };
    if (first === 'capabilities') return { ...here, transcodersView: 'capabilities' };
    if (!first) return here;
    return { ...here, transcodersView: 'detail', transcoderId: decodeURIComponent(first), transcoderTab: pick(transcoderTabs, tab) };
  }
  if (path === '/settings' || path.startsWith('/settings/')) {
    const key = path.slice('/settings/'.length);
    return { ...base, path: '/settings', settingsSection: sectionOf(key) ? (key as SectionKey) : 'general' };
  }
  // Component stories for design work: not in the menu, App.svelte shows it to administrators only.
  if (path === '/dev/components') return { ...base, path: '/dev' };
  if (path === '/sessions/statistics') return { ...base, path: '/sessions', sessionsTab: 'statistics' };
  if (path === '/softcams') return { ...base, path: '/cas' };
  if (path === '/cas/systems') return { ...base, path: '/cas', casTab: 'systems' };
  if (path.startsWith(STREAM_PREFIX) && path.length > STREAM_PREFIX.length) {
    const [id, tab] = path.slice(STREAM_PREFIX.length).split('/');
    if (id === NEW) {
      const from = tab ? decodeURIComponent(tab) : null;
      return { ...base, path: '/streams', creating: { from }, tab: pick(streamTabs.filter((t) => t.settings), query.get('tab')) };
    }
    // The old Config tab is Advanced now.
    return { ...base, path: '/streams', streamId: decodeURIComponent(id), tab: pick(streamTabs, tab === 'config' ? 'advanced' : tab) };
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
    const adapterId = decodeURIComponent(id);
    if (rest === 'scan') return { ...adapters, adapterId, adapterView: 'scan' };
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
  creating = $state<Creating | null>(null);
  muxId = $state<string | null>(null);
  muxTab = $state<MuxTab>('overview');
  muxCreating = $state<Creating | null>(null);
  adapterId = $state<string | null>(null);
  adapterView = $state<AdapterView>('list');
  adapterTab = $state<AdapterTab>('overview');
  casTab = $state<CasTab>('softcams');
  sessionsTab = $state<SessionsTab>('live');
  settingsSection = $state<SectionKey>('general');
  transcodersView = $state<TranscodersView>('live');
  transcoderId = $state<string | null>(null);
  transcoderTab = $state<TranscoderTab>('overview');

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
    this.creating = here.creating;
    this.muxId = here.muxId;
    this.muxTab = here.muxTab;
    this.muxCreating = here.muxCreating;
    this.adapterId = here.adapterId;
    this.adapterView = here.adapterView;
    this.adapterTab = here.adapterTab;
    this.casTab = here.casTab;
    this.sessionsTab = here.sessionsTab;
    this.settingsSection = here.settingsSection;
    this.transcodersView = here.transcodersView;
    this.transcoderId = here.transcoderId;
    this.transcoderTab = here.transcoderTab;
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

export function streamHref(id: string, tab?: StreamTab): string {
  const suffix = tab && tab !== 'overview' ? `/${tab}` : '';
  return `#${STREAM_PREFIX}${encodeURIComponent(id)}${suffix}`;
}

/** The page in create mode for a new stream, optionally starting from a copy of another one. */
export function newStreamHref(from?: string, tab?: StreamTab): string {
  return `#${STREAM_PREFIX}${NEW}${from ? `/${encodeURIComponent(from)}` : ''}${tab && tab !== 'overview' ? `?tab=${tab}` : ''}`;
}

/** The conditional access page on one of its tabs. */
export function casHref(tab?: CasTab): string {
  return tab === 'systems' ? '#/cas/systems' : '#/cas';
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

/** The scan wizard of an adapter. */
export function adapterScanHref(id: string): string {
  return `#${ADAPTER_PREFIX}${encodeURIComponent(id)}/scan`;
}

/** The list of the DVB devices of this machine. */
export function adapterDevicesHref(): string {
  return `#${ADAPTER_PREFIX}${DEVICES}`;
}

/** The transcoders page: the live list (no argument), the profiles or the capabilities. */
export function transcodersHref(view?: 'profiles' | 'capabilities'): string {
  return view ? `#${TRANSCODER_PREFIX}${view}` : '#/transcoders';
}

/** The page of one transcoder, optionally on one of its tabs. */
export function transcoderHref(id: string, tab?: TranscoderTab): string {
  const suffix = tab && tab !== 'overview' ? `/${tab}` : '';
  return `#${TRANSCODER_PREFIX}${encodeURIComponent(id)}${suffix}`;
}
