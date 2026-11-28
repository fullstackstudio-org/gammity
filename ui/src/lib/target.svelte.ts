// Which gammity server the dashboard talks to: this one (same origin, session cookie) or one of
// `ui.servers` (its own origin, `Authorization: Bearer <token>`; the remote server must list this
// dashboard's origin in its `http.cors_origins`). Login, `/auth/*` and the server list always stay
// on this server.

import type { UserRole } from './api-types';

class Target {
  /** Name of the selected remote server; null = this server. */
  name = $state<string | null>(null);
  /** Base URL of the remote server without a trailing slash; '' = this server. */
  base = $state('');
  /** API token for the remote server. Kept in memory only. */
  token = $state<string | null>(null);
  /** The role of the token on the remote server (from its `/auth/me`). */
  remoteRole = $state<UserRole | null>(null);

  get remote(): boolean {
    return this.base !== '';
  }

  /** The URL of an API path on the selected server; `local` forces this server. */
  url(path: string, local = false): string {
    return local || !this.remote ? path : `${this.base}${path}`;
  }

  /** Headers and credentials for a request to the selected server. */
  init(local = false): { headers: Record<string, string>; credentials: RequestCredentials } {
    if (local || !this.remote) return { headers: {}, credentials: 'same-origin' };
    return {
      headers: this.token ? { Authorization: `Bearer ${this.token}` } : {},
      credentials: 'omit',
    };
  }

  /** The WebSocket URL and subprotocols (a browser cannot send headers on a WebSocket). */
  socket(): { url: string; protocols: string[] } {
    if (!this.remote) {
      const scheme = window.location.protocol === 'https:' ? 'wss' : 'ws';
      return { url: `${scheme}://${window.location.host}/api/v1/ws`, protocols: [] };
    }
    const url = `${this.base.replace(/^http/, 'ws')}/api/v1/ws`;
    return { url, protocols: this.token ? ['gammity.v1', `gammity.bearer.${this.token}`] : ['gammity.v1'] };
  }

  set(name: string | null, base: string, token: string | null) {
    this.name = name;
    this.base = base.replace(/\/+$/, '');
    this.token = token;
    this.remoteRole = null;
  }
}

export const target = new Target();
