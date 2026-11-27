// Tiny hash router: the route is the part after "#/".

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

function currentPath(): string {
  const raw = window.location.hash.replace(/^#/, '');
  const path = raw.startsWith('/') ? raw.split('?')[0] : '';
  return routes.some((r) => r.path === path) ? path : fallback.path;
}

class RouterState {
  path = $state(currentPath());

  constructor() {
    window.addEventListener('hashchange', () => {
      this.path = currentPath();
    });
  }

  get route(): Route {
    return routes.find((r) => r.path === this.path) ?? fallback;
  }
}

export const router = new RouterState();
