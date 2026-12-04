// What the dashboard asks the cluster for the Sharing rows: the shared parts every node is given and who the
// controller is (`GET /cluster/shared`), and where the controller's dashboard is. Used by the node page and
// by the Add node wizard; the rows themselves are in sharing.ts.

import { api } from './api';
import type { NodeDetail } from './api-types';
import type { Component, Controller, SharedPart } from './sharing';

export interface SharedView {
  controller?: string | null;
  is_controller: boolean;
  nodes: { id: string; parts: SharedPart[]; components?: Component[] }[];
}

export const loadSharedView = (): Promise<SharedView> => api.get<SharedView>('/cluster/shared');

/** The controller as the section needs it. `previous` saves asking for the address again while the controller stays the same. */
export async function controllerOf(view: SharedView, previous: Controller | null = null): Promise<Controller> {
  const id = view.controller ?? null;
  if (view.is_controller) return { self: true, id, href: null };
  let href = previous && previous.id === id ? previous.href : null;
  if (id && href === null) {
    try {
      const d = await api.get<NodeDetail>(`/nodes/${encodeURIComponent(id)}`);
      const neighbor = d.entries.find((e) => e.row.relation === 'neighbor');
      const apiUrl = (neighbor?.entry as { api_url?: unknown } | undefined)?.api_url;
      const url = typeof apiUrl === 'string' && apiUrl !== '' ? apiUrl : (d.entries[0]?.row.manage?.url ?? null);
      href = url ? url.replace(/\/+$/, '') : null;
    } catch {
      href = null;
    }
  }
  return { self: false, id, href };
}
