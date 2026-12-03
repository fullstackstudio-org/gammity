// Keeps "Reachable for the other server at" with the server: `link.advertise` in the config, written
// with the normal config write (PUT /config with If-Match). The browser's own memory
// (`rememberAddress`) stays as the fallback for a server that does not know the setting yet.

import { api } from './api';
import type { ConfigView } from './api-types';
import { addressProblem } from './pairing';

/**
 * Makes `url` the advertised address of the link of this server. Returns false when it could not be
 * saved (an older server, a read-only config, or no right to write): the caller keeps it in the
 * browser instead. Nothing is written when the config has the address already.
 */
export async function saveLinkAdvertise(url: string): Promise<boolean> {
  const address = url.trim().replace(/\/$/, '');
  if (addressProblem(address) !== null) return false;
  try {
    const reply = await api.read<ConfigView>('/config');
    const config = structuredClone((reply.data.config ?? {}) as Record<string, unknown>);
    const link = { ...((config.link as Record<string, unknown> | undefined) ?? {}) };
    if (link.advertise === address) return true;
    link.advertise = address;
    config.link = link;
    await api.change('PUT', '/config', reply.data.status.revision, config);
    return true;
  } catch {
    return false;
  }
}
