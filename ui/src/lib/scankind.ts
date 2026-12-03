// What kind of service a scan result is, and the filter of the services table. Pure; no imports of
// the app, so it runs under `npm run test:unit`.

import type { ScanServiceInfo } from './api-types';

export type ServiceKind = 'tv' | 'radio' | 'other';

const TV_TYPES = new Set([0x01, 0x11, 0x16, 0x17, 0x18, 0x19, 0x1f, 0x20]);
const RADIO_TYPES = new Set([0x02, 0x0a]);

/** TV, radio or something else (data, teletext): by the streams of the service first, then by its type. */
export function kindOf(s: ScanServiceInfo): ServiceKind {
  if (s.video > 0) return 'tv';
  if (s.audio > 0) return 'radio';
  if (s.service_type != null && TV_TYPES.has(s.service_type)) return 'tv';
  if (s.service_type != null && RADIO_TYPES.has(s.service_type)) return 'radio';
  return 'other';
}

export interface ServiceFilter {
  kind: 'all' | ServiceKind;
  access: 'all' | 'free' | 'scrambled';
  query: string;
}

export function filterServices(list: ScanServiceInfo[], f: ServiceFilter): ScanServiceInfo[] {
  const words = f.query.toLowerCase().split(/\s+/).filter((w) => w !== '');
  return list.filter((s) => {
    if (f.kind !== 'all' && kindOf(s) !== f.kind) return false;
    if (f.access === 'free' && s.scrambled) return false;
    if (f.access === 'scrambled' && !s.scrambled) return false;
    if (words.length === 0) return true;
    const hay = `${s.name ?? ''} ${s.provider ?? ''} ${s.pnr} ${s.lcn ?? ''}`.toLowerCase();
    return words.every((w) => hay.includes(w));
  });
}
