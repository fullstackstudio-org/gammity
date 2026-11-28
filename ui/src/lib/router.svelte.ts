// Tiny hash router: the route is the part after "#/". `#/streams/<id>` is the page of a stream,
// `#/streams/<id>/<tab>` one of its tabs; `#/multiplexes/<id>` is the page of a multiplex.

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
  { path: '/overview', label: 'Overview', icon: 'overview' },
  { path: '/streams', label: 'Streams', icon: 'streams' },
  { path: '/mosaic', label: 'Mosaic', icon: 'grid' },
  { path: '/multiplexes', label: 'Multiplexes', icon: 'multiplex' },
  { path: '/adapters', label: 'Adapters', icon: 'adapter' },
  { path: '/sessions', label: 'Sessions', icon: 'sessions' },
  { path: '/epg', label: 'EPG', icon: 'epg' },
  { path: '/settings', label: 'Settings', icon: 'gear', hidden: true },
  // The live state of softcams and CA systems; it sits in Settings > Conditional access.
  { path: '/cas', label: 'Conditional access', icon: 'key', hidden: true },
  { path: '/servers', label: 'All servers', icon: 'system', servers: true },
];

/** Pages that moved into Settings; their old addresses still work. */
const LEGACY: Record<string, SectionKey> = {
  '/users': 'users',
  '/config': 'json',
  '/system': 'system',
  '/logs': 'logs',
};

/** Whether a route belongs to the Settings area (the gear in the header is lit). */
export function inSettings(path: string): boolean {
  return path === '/settings' || path === '/cas';
}

export function settingsHref(key: SectionKey): string {
  return `#/settings/${key}`;
}


export type StreamTab = 'overview' | 'inputs' | 'outputs' | 'analysis' | 'sessions' | 'logs' | 'config';

export const streamTabs: { key: StreamTab; label: string }[] = [
  { key: 'overview', label: 'Overview' },
  { key: 'inputs', label: 'Inputs' },
  { key: 'outputs', label: 'Outputs' },
  { key: 'analysis', label: 'Analysis' },
  { key: 'sessions', label: 'Sessions' },
  { key: 'logs', label: 'Logs' },
  { key: 'config', label: 'Config' },
];

/** The tabs of the conditional access page. `/softcams` is the old address of the first one. */
export type CasTab = 'softcams' | 'systems';

export const casTabs: { key: CasTab; label: string }[] = [
  { key: 'softcams', label: 'Softcams' },
  { key: 'systems', label: 'CA systems' },
];

export type AdapterTab = 'overview' | 'services' | 'filters' | 'events';

export const adapterTabs: { key: AdapterTab; label: string }[] = [
  { key: 'overview', label: 'Overview' },
  { key: 'services', label: 'Services' },
  { key: 'filters', label: 'Filters' },
  { key: 'events', label: 'Events' },
];

/** What the adapters section shows: the list, the devices, one adapter, its editor or its scan wizard. */
export type AdapterView = 'list' | 'devices' | 'detail' | 'new' | 'edit' | 'scan';

const fallback = routes[0];
const STREAM_PREFIX = '/streams/';
const MUX_PREFIX = '/multiplexes/';
const ADAPTER_PREFIX = '/adapters/';

/** The stream editor: a new stream (optionally a copy of `from`) or an existing one. */
export type Editor = { mode: 'new'; from: string | null } | { mode: 'edit' } | null;

interface Location {
  path: string;
  /** Stream id on the stream page. */
  streamId: string | null;
  tab: StreamTab;
  editor: Editor;
  /** Multiplex id on the multiplex page. */
  muxId: string | null;
  muxEditor: Editor;
  /** Adapter id on the adapter pages. */
  adapterId: string | null;
  adapterView: AdapterView;
  adapterTab: AdapterTab;
  casTab: CasTab;
  settingsSection: SectionKey;
}

/** Marks the "new stream" or "new multiplex" page; `+` cannot appear in an id. */
const NEW = '+new';
const DEVICES = '+devices';

function current(): Location {
  const raw = window.location.hash.replace(/^#/, '');
  let path = raw.startsWith('/') ? raw.split('?')[0] : '';
  if (LEGACY[path]) {
    path = `/settings/${LEGACY[path]}`;
    window.history.replaceState(null, '', `#${path}`);
  }
  const base: Location = {
    path: fallback.path,
    streamId: null,
    tab: 'overview',
    editor: null,
    muxId: null,
    muxEditor: null,
    adapterId: null,
    adapterView: 'list',
    adapterTab: 'overview',
    casTab: 'softcams',
    settingsSection: 'general',
  };
  if (path === '/settings' || path.startsWith('/settings/')) {
    const key = path.slice('/settings/'.length);
    return { ...base, path: '/settings', settingsSection: sectionOf(key) ? (key as SectionKey) : 'general' };
  }
  if (path === '/softcams') return { ...base, path: '/cas' };
  if (path === '/cas/systems') return { ...base, path: '/cas', casTab: 'systems' };
  if (path.startsWith(STREAM_PREFIX) && path.length > STREAM_PREFIX.length) {
    const [id, tab] = path.slice(STREAM_PREFIX.length).split('/');
    if (id === NEW) {
      const from = tab ? decodeURIComponent(tab) : null;
      return { ...base, path: '/streams', editor: { mode: 'new', from } };
    }
    if (tab === 'edit') {
      return { ...base, path: '/streams', streamId: decodeURIComponent(id), editor: { mode: 'edit' } };
    }
    const known = streamTabs.find((t) => t.key === tab);
    return { ...base, path: '/streams', streamId: decodeURIComponent(id), tab: known ? known.key : 'overview' };
  }
  if (path.startsWith(MUX_PREFIX) && path.length > MUX_PREFIX.length) {
    const [id, rest] = path.slice(MUX_PREFIX.length).split('/');
    if (id === NEW) {
      const from = rest ? decodeURIComponent(rest) : null;
      return { ...base, path: '/multiplexes', muxEditor: { mode: 'new', from } };
    }
    if (rest === 'edit') {
      return { ...base, path: '/multiplexes', muxId: decodeURIComponent(id), muxEditor: { mode: 'edit' } };
    }
    return { ...base, path: '/multiplexes', muxId: decodeURIComponent(id) };
  }
  if (path.startsWith(ADAPTER_PREFIX) && path.length > ADAPTER_PREFIX.length) {
    const [id, rest] = path.slice(ADAPTER_PREFIX.length).split('/');
    const adapters = { ...base, path: '/adapters' };
    if (id === NEW) return { ...adapters, adapterView: 'new' };
    if (id === DEVICES) return { ...adapters, adapterView: 'devices' };
    const adapterId = decodeURIComponent(id);
    if (rest === 'edit') return { ...adapters, adapterId, adapterView: 'edit' };
    if (rest === 'scan') return { ...adapters, adapterId, adapterView: 'scan' };
    const known = adapterTabs.find((t) => t.key === rest);
    return { ...adapters, adapterId, adapterView: 'detail', adapterTab: known ? known.key : 'overview' };
  }
  return { ...base, path: routes.some((r) => r.path === path) ? path : fallback.path };
}

class RouterState {
  path = $state(current().path);
  streamId = $state<string | null>(current().streamId);
  tab = $state<StreamTab>(current().tab);
  editor = $state<Editor>(current().editor);
  muxId = $state<string | null>(current().muxId);
  muxEditor = $state<Editor>(current().muxEditor);
  adapterId = $state<string | null>(current().adapterId);
  adapterView = $state<AdapterView>(current().adapterView);
  adapterTab = $state<AdapterTab>(current().adapterTab);
  casTab = $state<CasTab>(current().casTab);
  settingsSection = $state<SectionKey>(current().settingsSection);

  constructor() {
    window.addEventListener('hashchange', () => {
      const here = current();
      this.path = here.path;
      this.streamId = here.streamId;
      this.tab = here.tab;
      this.editor = here.editor;
      this.muxId = here.muxId;
      this.muxEditor = here.muxEditor;
      this.adapterId = here.adapterId;
      this.adapterView = here.adapterView;
      this.adapterTab = here.adapterTab;
      this.casTab = here.casTab;
      this.settingsSection = here.settingsSection;
    });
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

/** The editor for an existing stream. */
export function editHref(id: string): string {
  return `#${STREAM_PREFIX}${encodeURIComponent(id)}/edit`;
}

/** The editor for a new stream, optionally starting from a copy of another one. */
export function newStreamHref(from?: string): string {
  return `#${STREAM_PREFIX}${NEW}${from ? `/${encodeURIComponent(from)}` : ''}`;
}

/** The conditional access page on one of its tabs. */
export function casHref(tab?: CasTab): string {
  return tab === 'systems' ? '#/cas/systems' : '#/cas';
}

/** The page of a multiplex. */
export function muxHref(id: string): string {
  return `#${MUX_PREFIX}${encodeURIComponent(id)}`;
}

/** The editor for an existing multiplex. */
export function muxEditHref(id: string): string {
  return `#${MUX_PREFIX}${encodeURIComponent(id)}/edit`;
}

/** The editor for a new multiplex, optionally starting from a copy of another one. */
export function newMuxHref(from?: string): string {
  return `#${MUX_PREFIX}${NEW}${from ? `/${encodeURIComponent(from)}` : ''}`;
}

/** The page of a DVB adapter, optionally on one of its tabs. */
export function adapterHref(id: string, tab?: AdapterTab): string {
  const suffix = tab && tab !== 'overview' ? `/${tab}` : '';
  return `#${ADAPTER_PREFIX}${encodeURIComponent(id)}${suffix}`;
}

/** The editor for an existing adapter. */
export function adapterEditHref(id: string): string {
  return `#${ADAPTER_PREFIX}${encodeURIComponent(id)}/edit`;
}

/** The editor for a new adapter. */
export function newAdapterHref(): string {
  return `#${ADAPTER_PREFIX}${NEW}`;
}

/** The scan wizard of an adapter. */
export function adapterScanHref(id: string): string {
  return `#${ADAPTER_PREFIX}${encodeURIComponent(id)}/scan`;
}

/** The list of the DVB devices of this machine. */
export function adapterDevicesHref(): string {
  return `#${ADAPTER_PREFIX}${DEVICES}`;
}
