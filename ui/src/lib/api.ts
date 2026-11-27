// Small REST client for /api/v1. Every response has the envelope { ok, data, revision } or
// { ok: false, error }; callers get `data` or an ApiFailure.

import type { ApiError } from './api-types';

export class ApiFailure extends Error {
  readonly status: number;
  readonly code: string;
  readonly details: NonNullable<ApiError['details']>;

  constructor(status: number, error: ApiError) {
    super(error.message);
    this.status = status;
    this.code = error.code;
    this.details = error.details ?? [];
  }
}

async function request<T>(method: string, path: string): Promise<T> {
  let response: Response;
  try {
    response = await fetch(`/api/v1${path}`, { method, headers: { Accept: 'application/json' } });
  } catch {
    throw new ApiFailure(0, { code: 'network', message: 'Cannot reach the server. Check that gammity is running.' });
  }
  let body: unknown = null;
  try {
    body = await response.json();
  } catch {
    // Not JSON (a proxy error page, for example); handled below.
  }
  const envelope = body as { ok?: boolean; data?: T; error?: ApiError } | null;
  if (envelope?.ok === true) return envelope.data as T;
  if (envelope?.error) throw new ApiFailure(response.status, envelope.error);
  throw new ApiFailure(response.status, {
    code: 'http',
    message: `Unexpected response from the server (HTTP ${response.status}).`,
  });
}

export const api = {
  get: <T>(path: string) => request<T>('GET', path),
  post: <T>(path: string) => request<T>('POST', path),
  delete: <T>(path: string) => request<T>('DELETE', path),
};

/** A message for people from any thrown value. */
export function errorText(e: unknown): string {
  if (e instanceof ApiFailure) return e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}
