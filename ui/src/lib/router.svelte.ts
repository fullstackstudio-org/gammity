// Tiny hash router: the route is the part after "#/". `#/streams/<id>` is the page of a stream,
// `#/streams/<id>/<tab>` one of its tabs.

export interface Route {
  path: string;
  label: string;
  icon: string;
}

export const routes: Route[] = [
  { path: '/overview', label: 'Overview', icon: 'overview' },
  { path: '/streams', label: 'Streams', icon: 'streams' },
  { path: '/sessions', label: 'Sessions', icon: 'sessions' },
  { path: '/epg', label: 'EPG', icon: 'epg' },
  { path: '/system', label: 'System', icon: 'system' },
  { path: '/logs', label: 'Logs', icon: 'logs' },
  { path: '/config', label: 'Config', icon: 'config' },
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

interface Location {
  path: string;
  /** Stream id on the stream page. */
  streamId: string | null;
  tab: StreamTab;
}

function current(): Location {
  const raw = window.location.hash.replace(/^#/, '');
  const path = raw.startsWith('/') ? raw.split('?')[0] : '';
  if (path.startsWith(STREAM_PREFIX) && path.length > STREAM_PREFIX.length) {
    const [id, tab] = path.slice(STREAM_PREFIX.length).split('/');
    const known = streamTabs.find((t) => t.key === tab);
    return { path: '/streams', streamId: decodeURIComponent(id), tab: known ? known.key : 'overview' };
  }
  return {
    path: routes.some((r) => r.path === path) ? path : fallback.path,
    streamId: null,
    tab: 'overview',
  };
}

class RouterState {
  path = $state(current().path);
  streamId = $state<string | null>(current().streamId);
  tab = $state<StreamTab>(current().tab);

  constructor() {
    window.addEventListener('hashchange', () => {
      const here = current();
      this.path = here.path;
      this.streamId = here.streamId;
      this.tab = here.tab;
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
