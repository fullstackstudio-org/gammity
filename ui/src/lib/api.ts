// Small REST client for /api/v1. Every response has the envelope { ok, data, revision } or
// { ok: false, error }; callers get `data` or an ApiFailure.

import type { ApiError } from './api-types';

export class ApiFailure extends Error {
  readonly status: number;
  readonly code: string;
  readonly details: NonNullable<ApiError['details']>;
  /** The running revision, when the server names it (a 409 conflict does). */
  readonly revision: string | null;

  constructor(status: number, error: ApiError, revision: string | null = null) {
    super(error.message);
    this.status = status;
    this.code = error.code;
    this.details = error.details ?? [];
    this.revision = revision;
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
}

async function request<T>(method: string, path: string, body?: unknown, ifMatch?: string): Promise<Reply<T>> {
  const headers: Record<string, string> = { Accept: 'application/json' };
  if (method !== 'GET' && csrfToken) headers['X-CSRF-Token'] = csrfToken;
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  if (ifMatch !== undefined) headers['If-Match'] = ifMatch;
  let response: Response;
  try {
    response = await fetch(`/api/v1${path}`, {
      method,
      headers,
      credentials: 'same-origin',
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new ApiFailure(0, { code: 'network', message: 'Cannot reach the server. Check that gammity is running.' });
  }
  let parsed: unknown = null;
  try {
    parsed = await response.json();
  } catch {
    // Not JSON (a proxy error page, for example); handled below.
  }
  const envelope = parsed as { ok?: boolean; data?: T; error?: ApiError; revision?: string } | null;
  if (envelope?.ok === true) return { data: envelope.data as T, revision: envelope.revision ?? '' };
  if (response.status === 401 && !path.startsWith('/auth/')) onUnauthorized?.();
  if (envelope?.error) throw new ApiFailure(response.status, envelope.error, envelope.revision ?? null);
  throw new ApiFailure(response.status, {
    code: 'http',
    message: `Unexpected response from the server (HTTP ${response.status}).`,
  });
}

export const api = {
  get: async <T>(path: string) => (await request<T>('GET', path)).data,
  post: async <T>(path: string, body?: unknown) => (await request<T>('POST', path, body)).data,
  delete: async <T>(path: string) => (await request<T>('DELETE', path)).data,
  /** GET that also returns the revision of the running config. */
  read: <T>(path: string) => request<T>('GET', path),
  /**
   * A change of the config: `revision` goes in `If-Match`. Returns the data and the new revision;
   * a 409 throws an ApiFailure with the running revision in `revision`.
   */
  change: <T>(method: 'POST' | 'PUT' | 'PATCH' | 'DELETE', path: string, revision: string, body?: unknown) =>
    request<T>(method, path, body, revision),
};

/** A message for people from any thrown value. */
export function errorText(e: unknown): string {
  if (e instanceof ApiFailure) return e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}
