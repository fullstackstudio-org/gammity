// The navigation model of the dashboard: the sections of the rail, the tabs under the title of
// each section, the vertical sub-navigation of Settings and the old addresses that redirect.
// Pure data and small helpers (no Svelte, no window), so the Playwright tests load this file too.

import { SECTIONS, sectionOf, type Section, type SectionKey } from './settings';

export type RailKey = 'overview' | 'streams' | 'dvb' | 'sessions' | 'epg' | 'mosaic' | 'logs' | 'cluster' | 'servers' | 'settings';

export interface RailItem {
  key: RailKey;
  label: string;
  icon: string;
  href: string;
  /** Router paths that belong to the section (the item is lit on them). */
  paths: string[];
  /** Only listed when `ui.servers` has entries. */
  servers?: boolean;
  /** Only listed when the config has a cluster or link peers. */
  cluster?: boolean;
  /** Sits at the bottom of the rail, above Help and the user. */
  bottom?: boolean;
}

export const RAIL: RailItem[] = [
  { key: 'overview', label: 'Overview', icon: 'overview', href: '#/overview', paths: ['/overview'] },
  { key: 'streams', label: 'Streams', icon: 'streams', href: '#/streams', paths: ['/streams', '/multiplexes', '/transcoders', '/media'] },
  { key: 'dvb', label: 'DVB', icon: 'adapter', href: '#/adapters', paths: ['/adapters'] },
  { key: 'sessions', label: 'Sessions', icon: 'sessions', href: '#/sessions', paths: ['/sessions'] },
  { key: 'epg', label: 'EPG', icon: 'epg', href: '#/epg', paths: ['/epg'] },
  { key: 'mosaic', label: 'Mosaic', icon: 'grid', href: '#/mosaic', paths: ['/mosaic'] },
  { key: 'logs', label: 'Logs', icon: 'logs', href: '#/logs', paths: ['/logs'] },
  { key: 'cluster', label: 'Cluster', icon: 'cluster', href: '#/cluster', paths: ['/cluster'], cluster: true },
  { key: 'servers', label: 'Servers', icon: 'system', href: '#/servers', paths: ['/servers'], servers: true },
  { key: 'settings', label: 'Settings', icon: 'gear', href: '#/settings', paths: ['/settings'], bottom: true },
];

export function railOf(path: string): RailKey | null {
  return RAIL.find((r) => r.paths.includes(path))?.key ?? null;
}

export interface NavTab {
  key: string;
  label: string;
  href: string;
  active: boolean;
}

/** Tabs of the Streams section: streams, multiplexes, transcoders and the media library. */
export function streamsTabs(path: string): NavTab[] {
  return [
    { key: 'streams', label: 'Streams', href: '#/streams', active: path === '/streams' },
    { key: 'multiplexes', label: 'Multiplexes', href: '#/multiplexes', active: path === '/multiplexes' },
    { key: 'transcoders', label: 'Transcoders', href: '#/transcoders', active: path === '/transcoders' },
    { key: 'media', label: 'Media', href: '#/media', active: path === '/media' },
  ];
}

/** Tabs of the Sessions section: who is watching now, and the viewing statistics. */
export function sessionsTabs(sessionsTab: 'live' | 'statistics'): NavTab[] {
  return [
    { key: 'live', label: 'Live', href: '#/sessions', active: sessionsTab === 'live' },
    { key: 'statistics', label: 'Statistics', href: '#/sessions/statistics', active: sessionsTab === 'statistics' },
  ];
}

export interface SettingsLink {
  key: SectionKey;
  label: string;
  href: string;
  active: boolean;
}

/** The vertical sub-navigation of Settings. */
export function settingsLinks(current: SectionKey, canAdmin: boolean): SettingsLink[] {
  return SECTIONS.filter((s) => !s.admin || canAdmin).map((s) => ({ key: s.key, label: s.label, href: settingsHref(s.key), active: s.key === current }));
}

/** The views of a `page` section the person may see (Backup & history: Versions, Audit log, ...). */
export function subViews(section: Section, canAdmin: boolean) {
  return (section.sub ?? []).filter((v) => !v.admin || canAdmin);
}

/** The page of one EPG guide source under Settings, EPG. */
export function epgSourceHref(id: string): string {
  return `#/settings/epg/sources/${encodeURIComponent(id)}`;
}

/** The page that adds a new EPG guide source. */
export const EPG_NEW = '+new';
export function newEpgSourceHref(): string {
  return `#/settings/epg/sources/${EPG_NEW}`;
}

/** The source id an EPG sub-view names (`sources/<id>`): null on the overview; `+new` for a new source. */
export function epgSourceOf(sub: string | null): string | null {
  return sub && sub.startsWith('sources/') ? decodeURIComponent(sub.slice('sources/'.length)) : null;
}

export function settingsHref(key: SectionKey, sub?: string): string {
  return `#/settings/${key}${sub ? `/${sub}` : ''}`;
}

/**
 * The address of a setting before the navigation overhaul -> where it lives now (paths without
 * the `#`; a query string stays with the caller). Null when the path is not an old one.
 */
const MOVED: Record<string, string> = {
  '/cas': '/settings/dvb',
  '/cas/systems': '/settings/dvb',
  '/softcams': '/settings/dvb',
  '/users': '/settings/access',
  '/config': '/settings/backup/json',
  '/system': '/settings/system',
  '/settings/logs': '/logs',
  // Sections that were merged or renamed.
  '/settings/http': '/settings/network',
  '/settings/rtmp': '/settings/network',
  '/settings/logging': '/settings/system',
  '/settings/servers': '/settings/system',
  '/settings/users': '/settings/access',
  '/settings/tokens': '/settings/access',
  '/settings/auth': '/settings/access',
  '/settings/integrations': '/settings/epg',
  '/settings/cas': '/settings/dvb',
  '/settings/monitoring': '/settings/alerts',
  '/settings/events': '/settings/alerts',
  '/settings/versions': '/settings/backup/versions',
  '/settings/audit': '/settings/backup/audit',
  '/settings/import': '/settings/backup/import',
  '/settings/json': '/settings/backup/json',
  '/settings/editor': '/settings/backup/json',
};

export function redirectLegacy(path: string): string | null {
  const trimmed = path.length > 1 ? path.replace(/\/+$/, '') : path;
  return MOVED[trimmed] ?? null;
}

/** Splits `/settings/<section>/<sub>` into a known section and the sub-view the address names (null: none, the page picks). */
export function parseSettingsPath(path: string): { section: SectionKey; sub: string | null } {
  const [, , key, sub, id] = path.split('/');
  const section = sectionOf(key ?? '');
  if (!section) return { section: 'general', sub: null };
  // The page of one EPG guide source: `/settings/epg/sources/<id>` (`+new` for a new one).
  if (section.key === 'epg' && sub === 'sources' && id) return { section: 'epg', sub: `sources/${id}` };
  const known = section.sub?.some((v) => v.key === sub);
  return { section: section.key, sub: known ? sub : null };
}
