// The other gammity servers of `ui.servers` and the switch between them. The list comes from this
// server (`GET /servers`); admins get the API token of a server with it, operators and observers
// (or anyone, for a server without a configured token) can paste a token, which lives in this tab only
// (sessionStorage) and is never sent anywhere but to that server.

import { api, ApiFailure } from './api';
import type { MeInfo, UiServerInfo } from './api-types';
import { live } from './live.svelte';
import { target } from './target.svelte';

const SELECTED_KEY = 'gammity-server';
const TOKEN_KEY = 'gammity-server-token:';

function session(): Storage | null {
  try {
    return window.sessionStorage;
  } catch {
    return null;
  }
}

class Servers {
  list = $state<UiServerInfo[]>([]);
  loaded = $state(false);
  /** Why switching failed, for the switcher. */
  error = $state<string | null>(null);
  /** A server that needs a token from the user before it can be shown. */
  needsToken = $state<UiServerInfo | null>(null);

  async load(): Promise<void> {
    try {
      this.list = await api.get<UiServerInfo[]>('/servers');
    } catch {
      this.list = [];
    }
    this.loaded = true;
    // Back to the server of the last visit in this tab.
    const last = session()?.getItem(SELECTED_KEY);
    if (last && !target.remote && this.list.some((s) => s.name === last)) await this.select(last);
  }

  /** A pasted token for `name` (sessionStorage), if any. */
  private pasted(name: string): string | null {
    return session()?.getItem(TOKEN_KEY + name) ?? null;
  }

  /** Shows server `name` (null: this server). Asks for a token when none is known. */
  async select(name: string | null, pastedToken?: string): Promise<void> {
    this.error = null;
    if (name === null) {
      session()?.removeItem(SELECTED_KEY);
      target.set(null, '', null);
      this.restartLive();
      return;
    }
    const server = this.list.find((s) => s.name === name);
    if (!server) return;
    if (pastedToken) session()?.setItem(TOKEN_KEY + name, pastedToken);
    const token = pastedToken ?? server.token ?? this.pasted(name);
    if (!token) {
      this.needsToken = server;
      return;
    }
    const previous = { name: target.name, base: target.base, token: target.token, role: target.remoteRole };
    target.set(server.name, server.url, token);
    // `/auth/me` of the API client always asks this server; ask the remote one directly.
    try {
      const response = await fetch(`${target.base}/api/v1/auth/me`, {
        headers: { Accept: 'application/json', Authorization: `Bearer ${token}` },
        credentials: 'omit',
      });
      const body = (await response.json().catch(() => null)) as { ok?: boolean; data?: MeInfo } | null;
      if (!response.ok || !body?.ok || !body.data) {
        throw new ApiFailure(response.status, {
          code: 'remote',
          message:
            response.status === 401
              ? `${server.name} refused the token.`
              : `${server.name} answered HTTP ${response.status}.`,
        });
      }
      target.remoteRole = body.data.role;
    } catch (e) {
      target.set(previous.name, previous.base, previous.token);
      target.remoteRole = previous.role;
      if (pastedToken) session()?.removeItem(TOKEN_KEY + name);
      this.error =
        e instanceof ApiFailure
          ? e.message
          : `Cannot reach ${server.name}. Check that it runs and allows this dashboard's address (Settings, Network, Cross-origin and proxies).`;
      return;
    }
    session()?.setItem(SELECTED_KEY, name);
    this.needsToken = null;
    this.restartLive();
  }

  private restartLive() {
    live.stop();
    live.reset();
    live.start();
  }
}

export const servers = new Servers();
