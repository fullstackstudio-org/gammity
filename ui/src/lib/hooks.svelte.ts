// The hooks of the running server (`GET /hooks`): the state of each endpoint and the script switch.
// One shared copy, so the status block, the hook picker of an input and the form of an endpoint
// agree. Nothing here ever holds an address or a secret: the API leaves them out.

import type { HookEndpointStatus, HookScriptsStatus, HooksStatus } from './api-types';
import { api, ApiFailure } from './api';

class Hooks {
  endpoints = $state.raw<HookEndpointStatus[]>([]);
  scripts = $state.raw<HookScriptsStatus | null>(null);
  loaded = $state(false);
  failure = $state<string | null>(null);
  private inflight: Promise<void> | null = null;

  /** Whether the server runs scripts. Unknown (not asked yet, or an older server) counts as no. */
  get scriptsOn(): boolean {
    return this.scripts?.enabled === true;
  }

  /** Reads the status again; calls while one read is running share it. */
  load(): Promise<void> {
    this.inflight ??= (async () => {
      try {
        const reply = await api.get<HooksStatus>('/hooks');
        this.endpoints = reply.endpoints;
        this.scripts = reply.scripts;
        this.failure = null;
      } catch (e) {
        // An older server has no /hooks: nothing to show, nothing to warn about.
        if (e instanceof ApiFailure && (e.status === 404 || e.status === 405)) {
          this.endpoints = [];
          this.scripts = null;
          this.failure = null;
        } else {
          this.failure = e instanceof Error ? e.message : String(e);
        }
      } finally {
        this.loaded = true;
        this.inflight = null;
      }
    })();
    return this.inflight;
  }

  /** Reads the status once, the first time somebody needs it. */
  ensure(): void {
    if (!this.loaded && !this.inflight) void this.load();
  }
}

export const hooks = new Hooks();
