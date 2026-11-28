// Tiny hash router: the route is the part after "#/". `#/streams/<id>` is the page of a stream,
// `#/streams/<id>/<tab>` one of its tabs.

export interface Route {
  path: string;
  label: string;
  icon: string;
  /** Only administrators see the page in the menu. */
  admin?: boolean;
}

export const routes: Route[] = [
  { path: '/overview', label: 'Overview', icon: 'overview' },
  { path: '/streams', label: 'Streams', icon: 'streams' },
  { path: '/sessions', label: 'Sessions', icon: 'sessions' },
  { path: '/epg', label: 'EPG', icon: 'epg' },
  { path: '/system', label: 'System', icon: 'system' },
  { path: '/logs', label: 'Logs', icon: 'logs' },
  { path: '/config', label: 'Config', icon: 'config' },
  { path: '/users', label: 'Users', icon: 'users', admin: true },
];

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

const fallback = routes[0];
const STREAM_PREFIX = '/streams/';

/** The stream editor: a new stream (optionally a copy of `from`) or an existing one. */
export type Editor = { mode: 'new'; from: string | null } | { mode: 'edit' } | null;

interface Location {
  path: string;
  /** Stream id on the stream page. */
  streamId: string | null;
  tab: StreamTab;
  editor: Editor;
}

/** Marks the "new stream" page; `+` cannot appear in a stream id. */
const NEW = '+new';

function current(): Location {
  const raw = window.location.hash.replace(/^#/, '');
  const path = raw.startsWith('/') ? raw.split('?')[0] : '';
  if (path.startsWith(STREAM_PREFIX) && path.length > STREAM_PREFIX.length) {
    const [id, tab] = path.slice(STREAM_PREFIX.length).split('/');
    if (id === NEW) {
      const from = tab ? decodeURIComponent(tab) : null;
      return { path: '/streams', streamId: null, tab: 'overview', editor: { mode: 'new', from } };
    }
    if (tab === 'edit') {
      return { path: '/streams', streamId: decodeURIComponent(id), tab: 'overview', editor: { mode: 'edit' } };
    }
    const known = streamTabs.find((t) => t.key === tab);
    return { path: '/streams', streamId: decodeURIComponent(id), tab: known ? known.key : 'overview', editor: null };
  }
  return {
    path: routes.some((r) => r.path === path) ? path : fallback.path,
    streamId: null,
    tab: 'overview',
    editor: null,
  };
}

class RouterState {
  path = $state(current().path);
  streamId = $state<string | null>(current().streamId);
  tab = $state<StreamTab>(current().tab);
  editor = $state<Editor>(current().editor);

  constructor() {
    window.addEventListener('hashchange', () => {
      const here = current();
      this.path = here.path;
      this.streamId = here.streamId;
      this.tab = here.tab;
      this.editor = here.editor;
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
