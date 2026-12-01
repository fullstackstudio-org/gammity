// Who is logged in. `GET /auth/me` decides whether the dashboard or the login page is shown;
// without users on the server (localhost only) the client is an anonymous administrator.

import { api, ApiFailure, setCsrfToken, setUnauthorizedHandler } from './api';
import type { MeInfo, UserRole } from './api-types';
import { target } from './target.svelte';

export type AuthStatus = 'checking' | 'login' | 'ready' | 'offline';

class AuthState {
  status = $state<AuthStatus>('checking');
  user = $state<string | null>(null);
  role = $state<UserRole>('observer');
  /** False when the server has no users (localhost only, no login). */
  enabled = $state(false);

  /** The role that counts on the server the dashboard shows: on a remote server the role of
   * its API token there (never more than the local role allowed to see that token). */
  get effectiveRole(): UserRole {
    return target.remote ? (target.remoteRole ?? 'observer') : this.role;
  }

  /** Stream actions: restart, switch input, close sessions, refresh EPG. */
  get canOperate(): boolean {
    const role = this.effectiveRole;
    return this.status === 'ready' && (role === 'admin' || role === 'operator');
  }

  /** Config and user changes. */
  get canAdmin(): boolean {
    return this.status === 'ready' && this.effectiveRole === 'admin';
  }

  private apply(me: MeInfo) {
    this.user = me.user ?? null;
    this.role = me.role;
    this.enabled = me.auth_enabled;
    setCsrfToken(me.csrf_token ?? null);
    this.status = me.role === 'stream' ? 'login' : 'ready';
  }

  private loggedOut() {
    this.user = null;
    setCsrfToken(null);
    this.status = 'login';
  }

  /** Asks the server who we are. */
  async check(): Promise<AuthStatus> {
    try {
      this.apply(await api.get<MeInfo>('/auth/me'));
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 401) this.loggedOut();
      else if (this.status === 'checking') this.status = 'offline';
    }
    return this.status;
  }

  /** Logs in; throws an ApiFailure with a message for people on failure. With `remember` the
   * server also sets a long-lived cookie that brings this browser back in ("Keep me signed in"). */
  async login(user: string, password: string, remember = false): Promise<void> {
    const me = await api.post<MeInfo>('/auth/login', { user, password, remember });
    if (me.role === 'stream') {
      await api.post('/auth/logout').catch(() => undefined);
      throw new ApiFailure(403, {
        code: 'forbidden_role',
        message: 'This account may only play streams; it has no access to the dashboard.',
      });
    }
    this.apply(me);
  }

  async logout(): Promise<void> {
    try {
      await api.post('/auth/logout');
    } finally {
      this.loggedOut();
    }
  }

  /** Called when any API request answered 401: the session ended. */
  sessionEnded() {
    if (this.enabled || this.status === 'ready') this.loggedOut();
  }
}

export const auth = new AuthState();

setUnauthorizedHandler(() => auth.sessionEnded());
