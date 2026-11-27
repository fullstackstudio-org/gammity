// Tiny hash router: the route is the part after "#/". `#/streams/<id>` is the detail of a stream.

export interface Route {
  path: string;
  label: string;
  description: string;
}

export const routes: Route[] = [
  { path: '/streams', label: 'Streams', description: 'Overzicht en beheer van alle streams.' },
  { path: '/sessies', label: 'Sessies', description: 'Actieve kijkers en verbindingen.' },
  { path: '/epg', label: 'EPG', description: 'Programmagids per stream.' },
  { path: '/systeem', label: 'Systeem', description: 'Belasting, geheugen en netwerk van de server.' },
  { path: '/logs', label: 'Logs', description: 'Live logregels van de server.' },
  { path: '/config', label: 'Config', description: 'Configuratie van gammity.' },
];

const fallback = routes[0];
const STREAM_PREFIX = '/streams/';

interface Location {
  path: string;
  /** Stream id on the detail route. */
  streamId: string | null;
}

function current(): Location {
  const raw = window.location.hash.replace(/^#/, '');
  const path = raw.startsWith('/') ? raw.split('?')[0] : '';
  if (path.startsWith(STREAM_PREFIX) && path.length > STREAM_PREFIX.length) {
    return { path: '/streams', streamId: decodeURIComponent(path.slice(STREAM_PREFIX.length)) };
  }
  return { path: routes.some((r) => r.path === path) ? path : fallback.path, streamId: null };
}

class RouterState {
  path = $state(current().path);
  streamId = $state<string | null>(current().streamId);

  constructor() {
    window.addEventListener('hashchange', () => {
      const here = current();
      this.path = here.path;
      this.streamId = here.streamId;
    });
  }

  get route(): Route {
    return routes.find((r) => r.path === this.path) ?? fallback;
  }
}

export const router = new RouterState();

export function streamHref(id: string): string {
  return `#${STREAM_PREFIX}${encodeURIComponent(id)}`;
}
