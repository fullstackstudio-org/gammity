// Small REST client for /api/v1. Every response has the envelope { ok, data, revision } or
// { ok: false, error }; callers get `data` or an ApiFailure.

import { generated, generatedOf } from './generated.svelte';
import { listenerChange, type ListenerChange } from './listenerchange.svelte';
import type { ApiError } from './api-types';
import { target } from './target.svelte';

/** The cluster controller a node names when it refuses a change of shared config. */
export interface ControllerRef {
  id?: string | null;
  /** Base URL of the controller's dashboard (`cluster.nodes[].api_url`). */
  api_url?: string | null;
  /** Its cluster listener. */
  url?: string | null;
}

export class ApiFailure extends Error {
  readonly status: number;
  readonly code: string;
  readonly details: NonNullable<ApiError['details']>;
  /** The running revision, when the server names it (a 409 conflict does). */
  readonly revision: string | null;
  /** For `409 not_controller`: the cluster controller where shared config is changed. */
  readonly controller: ControllerRef | null;

  constructor(status: number, error: ApiError, revision: string | null = null, controller: ControllerRef | null = null) {
    super(error.message);
    this.status = status;
    this.code = error.code;
    this.details = error.details ?? [];
    this.revision = revision;
    this.controller = controller;
  }
}

let csrfToken: string | null = null;
let onUnauthorized: (() => void) | null = null;

/** The CSRF token of the session; sent in `X-CSRF-Token` on every mutating request. */
export function setCsrfToken(token: string | null) {
  csrfToken = token;
}

/** Called when a request (other than the login itself) answers 401. */
export function setUnauthorizedHandler(handler: () => void) {
  onUnauthorized = handler;
}

/** A successful response with the revision of the running config. */
export interface Reply<T> {
  data: T;
  revision: string;
  /** Config writes: the change plan of what was applied. */
  plan?: unknown;
}

/** Paths that always go to this server, whichever server the dashboard shows. */
function isLocalPath(path: string): boolean {
  return path.startsWith('/auth/') || path === '/servers' || path.startsWith('/servers/');
}

async function request<T>(
  method: string,
  path: string,
  body?: unknown,
  ifMatch?: string,
  raw?: { data: Blob | FormData; type: string },
): Promise<Reply<T>> {
  const local = isLocalPath(path);
  const init = target.init(local);
  const headers: Record<string, string> = { Accept: 'application/json', ...init.headers };
  const sameOrigin = local || !target.remote;
  if (method !== 'GET' && csrfToken && sameOrigin) headers['X-CSRF-Token'] = csrfToken;
  // A form is sent without a content type: the browser adds it with the boundary.
  if (raw && !(raw.data instanceof FormData)) headers['Content-Type'] = raw.type;
  else if (body !== undefined) headers['Content-Type'] = 'application/json';
  if (ifMatch !== undefined) headers['If-Match'] = ifMatch;
  let response: Response;
  try {
    response = await fetch(target.url(`/api/v1${path}`, local), {
      method,
      headers,
      credentials: init.credentials,
      body: raw ? raw.data : body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new ApiFailure(0, {
      code: 'network',
      message: sameOrigin
        ? 'Cannot reach the server. Check that gammity is running.'
        : `Cannot reach ${target.name ?? 'the server'}. Check that it runs and allows this dashboard's address (Settings, Network, Cross-origin and proxies).`,
    });
  }
  let parsed: unknown = null;
  try {
    parsed = await response.json();
  } catch {
    // Not JSON (a proxy error page, for example); handled below.
  }
  const envelope = parsed as {
    ok?: boolean;
    data?: T;
    error?: ApiError;
    revision?: string;
    controller?: ControllerRef;
    plan?: unknown;
  } | null;
  if (envelope?.ok === true) {
    // A write that moved the listener this page uses: ask to reconnect (lock-out protection).
    const change = (parsed as { listener_change?: ListenerChange }).listener_change;
    if (change && sameOrigin) listenerChange.show(change);
    return { data: envelope.data as T, revision: envelope.revision ?? '', plan: envelope.plan };
  }
  // A refused remote token does not end the session on this server.
  if (response.status === 401 && !path.startsWith('/auth/') && sameOrigin) onUnauthorized?.();
  if (envelope?.error)
    throw new ApiFailure(response.status, envelope.error, envelope.revision ?? null, envelope.controller ?? null);
  throw new ApiFailure(response.status, {
    code: 'http',
    message: `Unexpected response from the server (HTTP ${response.status}).`,
  });
}

export const api = {
  get: async <T>(path: string) => (await request<T>('GET', path)).data,
  post: async <T>(path: string, body?: unknown) => (await request<T>('POST', path, body)).data,
  delete: async <T>(path: string) => (await request<T>('DELETE', path)).data,
  /** A PATCH that is not a config change (the display name of a media file). */
  patch: async <T>(path: string, body?: unknown) => (await request<T>('PATCH', path, body)).data,
  /** A POST of a multipart form (files). */
  form: async <T>(path: string, data: FormData) => (await request<T>('POST', path, undefined, undefined, { data, type: 'multipart/form-data' })).data,
  /** A PUT of a multipart form (replacing a library file). */
  formPut: async <T>(path: string, data: FormData) => (await request<T>('PUT', path, undefined, undefined, { data, type: 'multipart/form-data' })).data,
  /** A PUT that is not a config change (no revision): a runtime change such as a burned-in text. */
  put: async <T>(path: string, body?: unknown) => (await request<T>('PUT', path, body)).data,
  /** GET that also returns the revision of the running config. */
  read: <T>(path: string) => request<T>('GET', path),
  /**
   * A change of the config: `revision` goes in `If-Match`. Returns the data and the new revision;
   * a 409 throws an ApiFailure with the running revision in `revision`.
   */
  change: async <T>(method: 'POST' | 'PUT' | 'PATCH' | 'DELETE', path: string, revision: string, body?: unknown) => {
    const reply = await request<T>(method, path, body, revision);
    // Secrets the server generated for this write are shown once (task 18.6).
    if (method === 'PUT' && path === '/config') generated.show(generatedOf(reply.data));
    return reply;
  },
  /** A POST whose body is raw data (an imported configuration), not JSON. */
  raw: async <T>(path: string, data: Blob, type: string) =>
    (await request<T>('POST', path, undefined, undefined, { data, type })).data,
  /** A PUT whose body is raw data (a logo file). */
  putRaw: async <T>(path: string, data: Blob, type: string) =>
    (await request<T>('PUT', path, undefined, undefined, { data, type })).data,
  /** A config change whose body is a file (a stream picture). */
  upload: <T>(path: string, revision: string, data: Blob, type: string) =>
    request<T>('POST', path, undefined, revision, { data, type }),
};

/** Fetches a binary resource of the selected server (a preview or a stream picture). */
export function fetchBinary(path: string): Promise<Response> {
  const init = target.init();
  return fetch(target.url(path), { headers: init.headers, credentials: init.credentials });
}

/** A message for people from any thrown value. */
export function errorText(e: unknown): string {
  if (e instanceof ApiFailure) {
    // Shared cluster config is changed on the controller: say where it is.
    if (e.code === 'not_controller' && e.controller?.api_url) return `${e.message} (${e.controller.api_url})`;
    return e.message;
  }
  if (e instanceof Error) return e.message;
  return String(e);
}
