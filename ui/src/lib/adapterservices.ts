// The services of a transponder as the adapter page lists them: what kind each one is, and the
// search and filters of the list. Pure; no imports of the app, so it runs under `npm run test:unit`.

import type { AdapterService } from './api-types';
import { kindOf, type ServiceKind } from './scankind.ts';

export interface ServiceListFilter {
  kind: 'all' | ServiceKind;
  access: 'all' | 'free' | 'scrambled';
  query: string;
}

/** TV, radio or something else: by the tracks of the service first, then by its type. */
export function serviceKind(s: AdapterService): ServiceKind {
  const count = (kind: string) => s.streams.filter((e) => e.kind === kind).length;
  return kindOf({ video: count('video'), audio: count('audio'), service_type: s.service_type } as Parameters<typeof kindOf>[0]);
}

/** The services that pass the search (every word must occur in the name, provider or program number) and the filters. */
export function filterAdapterServices(list: AdapterService[], f: ServiceListFilter): AdapterService[] {
  const words = f.query.toLowerCase().split(/\s+/).filter((w) => w !== '');
  return list.filter((s) => {
    if (f.kind !== 'all' && serviceKind(s) !== f.kind) return false;
    if (f.access === 'free' && s.scrambled) return false;
    if (f.access === 'scrambled' && !s.scrambled) return false;
    if (words.length === 0) return true;
    const hay = `${s.name ?? ''} ${s.provider ?? ''} ${s.pnr}`.toLowerCase();
    return words.every((w) => hay.includes(w));
  });
}

/** Tracks of a service in words: "1 video, 2 audio"; empty until the PMT was seen. */
export function trackSummary(s: AdapterService): string {
  const count = (kind: string) => s.streams.filter((e) => e.kind === kind).length;
  const parts: string[] = [];
  if (count('video') > 0) parts.push(`${count('video')} video`);
  if (count('audio') > 0) parts.push(`${count('audio')} audio`);
  return parts.join(', ');
}
