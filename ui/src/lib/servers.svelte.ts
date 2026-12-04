// The other gammity servers of `ui.servers` and the switch between them. The list comes from this
// server (`GET /servers`); admins get the API token of a server with it, operators and observers
// (or anyone, for a server without a configured token) can paste a token, which lives in this tab only
// (sessionStorage) and is never sent anywhere but to that server.

import { api, ApiFailure } from './api';
import type { MeInfo, NodeRow, NodesOverview, UiServerInfo } from './api-types';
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
  /** What `GET /servers` lists (with the API token of each, for admins). */
  private base = $state.raw<UiServerInfo[]>([]);
  /** The nodes of the last `GET /nodes`; the `nodes` topic replaces it while a page watches it. */
  private fetched = $state.raw<NodeRow[]>([]);
  loaded = $state(false);

  /**
   * The servers the switcher offers: every node with dashboard access (`manage`), whatever it is to
   * this server, plus what `GET /servers` lists that the nodes do not (an older server has no
   * `/nodes`). A node of the same name takes its address and token from `GET /servers`.
   */
  get list(): UiServerInfo[] {
    const rows = live.nodes?.nodes ?? this.fetched;
    const out: UiServerInfo[] = [];
    for (const row of rows) {
      if (!row.manage?.url || out.some((s) => s.name === row.id)) continue;
      const known = this.base.find((s) => s.name === row.id);
      out.push(known ?? { name: row.id, url: row.manage.url, has_token: row.manage.has_token });
    }
    for (const s of this.base) if (!out.some((o) => o.name === s.name)) out.push(s);
    return out;
  }
  /** Why switching failed, for the switcher. */
  error = $state<string | null>(null);
  /** A server that needs a token from the user before it can be shown. */
  needsToken = $state<UiServerInfo | null>(null);

  /** Asks the server again which other servers can be shown (after a config change). */
  async refresh(): Promise<void> {
    const [base, nodes] = await Promise.all([
      api.get<UiServerInfo[]>('/servers').catch(() => [] as UiServerInfo[]),
      api.get<NodesOverview>('/nodes').catch(() => null),
    ]);
    this.base = base;
    this.fetched = nodes?.nodes ?? [];
  }

  async load(): Promise<void> {
    await this.refresh();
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
