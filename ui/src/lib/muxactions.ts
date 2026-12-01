// Changes to one multiplex's config that need no form: turning it on or off and deleting it, and
// the restart of its multiplexer task. The revision a change is based on is read just before.

import type { MuxWrite } from './api-types';
import { api, ApiFailure, errorText } from './api';
import { auth } from './auth.svelte';
import { live } from './live.svelte';
import { toasts } from './toast.svelte';

/** Why a multiplex cannot be turned on or off right now, or `undefined` when it can. */
export function muxSwitchReason(): string | undefined {
  if (!auth.canOperate) return 'Your role cannot turn multiplexes on or off';
  if (!live.configWritable) return 'The configuration is read-only on this server';
  return undefined;
}

async function currentRevision(id: string): Promise<string> {
  return (await api.read(`/multiplexes/${encodeURIComponent(id)}`)).revision;
}

function failureText(e: unknown): string {
  if (e instanceof ApiFailure && e.code === 'revision_conflict') {
    return 'The configuration changed in the meantime. Try again.';
  }
  if (e instanceof ApiFailure && e.code === 'config_read_only') {
    return 'The configuration is read-only on this server.';
  }
  return errorText(e);
}

/** Writes `enabled` of a multiplex; returns whether it worked. */
export async function setMuxEnabled(id: string, name: string, enabled: boolean): Promise<boolean> {
  try {
    const revision = await currentRevision(id);
    await api.change<MuxWrite>('POST', `/multiplexes/${encodeURIComponent(id)}/${enabled ? 'enable' : 'disable'}`, revision);
    toasts.show('ok', enabled ? `Multiplex ${name} turned on.` : `Multiplex ${name} turned off.`);
    return true;
  } catch (e) {
    toasts.show('bad', `Multiplex ${name} not turned ${enabled ? 'on' : 'off'}: ${failureText(e)}`);
    return false;
  }
}

/**
 * Removes a multiplex from the config; returns whether it worked. `revision` is the one a review
 * was opened at: a config that moved on meanwhile answers 409 and nothing is removed.
 */
export async function deleteMux(id: string, name: string, revision?: string): Promise<boolean> {
  try {
    const rev = revision ?? (await currentRevision(id));
    await api.change<MuxWrite>('DELETE', `/multiplexes/${encodeURIComponent(id)}`, rev);
    toasts.show('ok', `Multiplex ${name} deleted.`);
    return true;
  } catch (e) {
    toasts.show('bad', `Multiplex ${name} not deleted: ${failureText(e)}`);
    return false;
  }
}

/** Restarts the multiplexer task of a multiplex; returns whether it worked. */
export async function restartMux(id: string): Promise<boolean> {
  try {
    await api.post(`/multiplexes/${encodeURIComponent(id)}/restart`);
    toasts.show('ok', 'Multiplexer restarted.');
    return true;
  } catch (e) {
    toasts.show('bad', `Multiplexer not restarted: ${errorText(e)}`);
    return false;
  }
}
