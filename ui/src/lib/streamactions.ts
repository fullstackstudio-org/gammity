// Changes to one stream's config that need no form: turning it on or off and deleting it.
// Both name the revision they are based on, read just before: the change applies to the config as it
// is now, and a file edit that has not been loaded yet still stops it with a conflict message.

import type { StreamWrite } from './api-types';
import { api, ApiFailure, errorText } from './api';
import { auth } from './auth.svelte';
import { live } from './live.svelte';
import { toasts } from './toast.svelte';

/** Why a stream cannot be changed right now, or `undefined` when it can. */
export function switchReason(): string | undefined {
  if (!auth.canOperate) return 'Your role cannot turn streams on or off';
  if (!live.configWritable) return 'The configuration is read-only on this server';
  return undefined;
}

async function currentRevision(id: string): Promise<string> {
  return (await api.read(`/streams/${encodeURIComponent(id)}`)).revision;
}

function failureText(e: unknown): string {
  if (e instanceof ApiFailure && e.code === 'revision_conflict') {
    return 'The configuration changed in the meantime. Nothing was changed; review it again.';
  }
  if (e instanceof ApiFailure && e.code === 'config_read_only') {
    return 'The configuration is read-only on this server.';
  }
  return errorText(e);
}

/** Writes `enabled` of a stream; returns whether it worked. */
export async function setStreamEnabled(id: string, name: string, enabled: boolean): Promise<boolean> {
  try {
    const revision = await currentRevision(id);
    await api.change<StreamWrite>('POST', `/streams/${encodeURIComponent(id)}/${enabled ? 'enable' : 'disable'}`, revision);
    toasts.show('ok', enabled ? `Stream ${name} turned on.` : `Stream ${name} turned off.`);
    return true;
  } catch (e) {
    toasts.show('bad', `Stream ${name} not turned ${enabled ? 'on' : 'off'}: ${failureText(e)}`);
    return false;
  }
}

/**
 * Removes a stream from the config; returns whether it worked. `revision` is the one a review was
 * opened at: a config that moved on meanwhile answers 409 and nothing is removed.
 */
export async function deleteStream(id: string, name: string, revision?: string): Promise<boolean> {
  try {
    const rev = revision ?? (await currentRevision(id));
    await api.change<StreamWrite>('DELETE', `/streams/${encodeURIComponent(id)}`, rev);
    toasts.show('ok', `Stream ${name} deleted.`);
    return true;
  } catch (e) {
    toasts.show('bad', `Stream ${name} not deleted: ${failureText(e)}`);
    return false;
  }
}

/** Restarts the stream task and its inputs; returns whether it worked. */
export async function restartStream(id: string, name: string): Promise<boolean> {
  try {
    await api.post(`/streams/${encodeURIComponent(id)}/restart`);
    toasts.show('ok', `Stream ${name} restarted.`);
    return true;
  } catch (e) {
    toasts.show('bad', `Stream ${name} not restarted: ${errorText(e)}`);
    return false;
  }
}
