// Finished scan results kept on the server (`<data_dir>/scans`, `GET /scans`). The server saves
// every scan that ends with services; the dashboard only lists, opens, exports and removes them.

import type { SavedScan, SavedScanMeta } from './api-types';
import { api } from './api';

const path = (id: string) => `/scans/${encodeURIComponent(id)}`;

/** Newest first; `adapter` limits it to one adapter. */
export const listSaved = (adapter?: string | null): Promise<SavedScanMeta[]> =>
  api.get<SavedScanMeta[]>(adapter ? `/scans?adapter=${encodeURIComponent(adapter)}` : '/scans');

/** The whole result of one saved scan. */
export const getSaved = (id: string): Promise<SavedScan> => api.get<SavedScan>(path(id));

export const removeSaved = (id: string): Promise<unknown> => api.delete(path(id));
