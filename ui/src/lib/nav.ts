// The navigation model of the dashboard: the sections of the rail, the tabs under the title of
// each section, the vertical sub-navigation of Settings and the old addresses that redirect.
// Pure data and small helpers (no Svelte, no window), so the Playwright tests load this file too.

import { SECTIONS, sectionOf, type Section, type SectionKey } from './settings.ts';

export type RailKey = 'overview' | 'streams' | 'dvb' | 'sessions' | 'epg' | 'mosaic' | 'logs' | 'nodes' | 'settings';

export interface RailItem {
  key: RailKey;
  label: string;
  icon: string;
  href: string;
  /** Router paths that belong to the section (the item is lit on them). */
  paths: string[];
  /** Sits at the bottom of the rail, above Help and the user. */
  bottom?: boolean;
  /** Listed only while this `ui.features` switch is on (see `featureOn`). */
  feature?: 'mosaic';
}

export const RAIL: RailItem[] = [
  { key: 'overview', label: 'Overview', icon: 'overview', href: '#/overview', paths: ['/overview'] },
  { key: 'streams', label: 'Streams', icon: 'streams', href: '#/streams', paths: ['/streams', '/multiplexes', '/transcoders', '/media'] },
  { key: 'dvb', label: 'DVB', icon: 'adapter', href: '#/adapters', paths: ['/adapters'] },
  { key: 'sessions', label: 'Sessions', icon: 'sessions', href: '#/sessions', paths: ['/sessions'] },
  { key: 'epg', label: 'EPG', icon: 'epg', href: '#/epg', paths: ['/epg'] },
  { key: 'mosaic', label: 'Mosaic', icon: 'grid', href: '#/mosaic', paths: ['/mosaic'], feature: 'mosaic' },
  { key: 'logs', label: 'Logs', icon: 'logs', href: '#/logs', paths: ['/logs'] },
  // Always listed. The old Cluster and Servers pages (until they are removed) light it too.
  { key: 'nodes', label: 'Nodes', icon: 'cluster', href: '#/nodes', paths: ['/nodes', '/cluster', '/servers'] },
  { key: 'settings', label: 'Settings', icon: 'gear', href: '#/settings', paths: ['/settings'], bottom: true },
];

/** Whether the config has a cluster or link peers: then the Cluster tab of a stream is listed and the Nodes page has the cluster tabs. */
export function clusterPresent(config: unknown): boolean {
  const cfg = config as { cluster?: unknown; link?: { peers?: unknown[]; upstreams?: unknown[]; mirrors?: unknown[] } } | null | undefined;
  return !!cfg && (!!cfg.cluster || (cfg.link?.peers?.length ?? 0) + (cfg.link?.upstreams?.length ?? 0) + (cfg.link?.mirrors?.length ?? 0) > 0);
}

export function railOf(path: string): RailKey | null {
  return RAIL.find((r) => r.paths.includes(path))?.key ?? null;
}

type Features = { mosaic?: boolean; tags?: boolean };

/**
 * Whether an optional dashboard part of `ui.features` is on. Mosaic is off unless switched on;
 * tags and categories are on unless switched off. A config that has not loaded yet counts as the
 * default.
 */
export function featureOn(config: unknown, name: keyof Features): boolean {
  const f = (config as { ui?: { features?: Features } } | null | undefined)?.ui?.features;
  if (name === 'mosaic') return f?.mosaic === true;
  return f?.tags !== false;
}

export interface NavTab {
  key: string;
  label: string;
  href: string;
  active: boolean;
}

/**
 * Whether the Transcoded streams tab of the Streams section is listed: when `ui.features.transcoders`
 * is on, or when the config already has a shared transcoder (so an existing setup keeps its tab).
 * A missing `ui.features` (an older server) counts as off. The page itself stays reachable at
 * `#/transcoders` either way.
 */
export function transcodersTabShown(config: unknown): boolean {
  const cfg = config as { ui?: { features?: { transcoders?: boolean } }; transcoders?: unknown[] } | null | undefined;
  if (!cfg) return false;
  return cfg.ui?.features?.transcoders === true || (Array.isArray(cfg.transcoders) && cfg.transcoders.length > 0);
}

/**
 * Whether the Multiplexes tab is listed: on unless `ui.features.multiplexes` is false, and always
 * while the config has a multiplex. A missing `ui.features` (an older server) or a config that has
 * not loaded yet counts as on. `#/multiplexes` stays reachable either way.
 */
export function multiplexesTabShown(config: unknown): boolean {
  const cfg = config as { ui?: { features?: { multiplexes?: boolean } }; multiplexes?: unknown[] } | null | undefined;
  if (!cfg) return true;
  return cfg.ui?.features?.multiplexes !== false || (Array.isArray(cfg.multiplexes) && cfg.multiplexes.length > 0);
}

/**
 * Tabs of the Streams section: streams, multiplexes, transcoded streams and the media library. The
 * Transcoded streams tab is left out unless `showTranscoders` (see `transcodersTabShown`) and the
 * Multiplexes tab when `showMultiplexes` is false (see `multiplexesTabShown`); each is always
 * listed while its own page is open, so the page never has an active tab that is missing.
 */
export function streamsTabs(path: string, showTranscoders = false, showMultiplexes = true): NavTab[] {
  const tabs: NavTab[] = [{ key: 'streams', label: 'Streams', href: '#/streams', active: path === '/streams' }];
  if (showMultiplexes || path === '/multiplexes') {
    tabs.push({ key: 'multiplexes', label: 'Multiplexes', href: '#/multiplexes', active: path === '/multiplexes' });
  }
  if (showTranscoders || path === '/transcoders') {
    tabs.push({ key: 'transcoders', label: 'Transcoded streams', href: '#/transcoders', active: path === '/transcoders' });
  }
  tabs.push({ key: 'media', label: 'Media', href: '#/media', active: path === '/media' });
  return tabs;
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
  // Capabilities and GPUs moved from the Transcoded streams tab to Settings, System (2026-12-03).
  '/transcoders/capabilities': '/settings/system',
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
  '/settings/json': '/settings/backup/json',
  '/settings/editor': '/settings/backup/json',
  // The cluster views moved under Nodes (2026-12-04). The other cluster addresses wait for the
  // old pages to go: see `REMOVED_PAGE_REDIRECTS`.
  '/cluster/topology': '/nodes/topology',
  '/cluster/jobs': '/nodes/jobs',
  '/cluster/dvr': '/nodes/dvr',
  '/cluster/balancer': '/nodes/balancer',
  '/cluster/shared': '/nodes/shared',
  '/cluster/settings': '/nodes/settings',
};

/**
 * Where the addresses of the screens that Nodes replaces go once those screens are gone (the Link,
 * Cluster nodes and Servers pages, removed in the same release as the Nodes pages). Until then the
 * pages answer on these addresses themselves; the removal merges this table into `MOVED`.
 */
export const REMOVED_PAGE_REDIRECTS: Record<string, string> = {
  '/cluster': '/nodes',
  '/cluster/nodes': '/nodes',
  '/cluster/link': '/nodes',
  '/servers': '/nodes',
};

/** The tabs of the Nodes page that are the cluster views (`#/nodes/<tab>`); the list itself is `#/nodes`. */
export const NODES_CLUSTER_TABS = ['topology', 'jobs', 'dvr', 'balancer', 'shared', 'settings'] as const;
export type NodesTab = (typeof NODES_CLUSTER_TABS)[number];

export interface NodesTabItem {
  key: 'nodes' | NodesTab;
  label: string;
  href: string;
  active: boolean;
}

const NODES_TAB_LABEL: Record<NodesTab, string> = {
  topology: 'Topology',
  jobs: 'Jobs',
  dvr: 'Archives',
  balancer: 'Balancer',
  shared: 'Shared configuration',
  settings: 'Settings',
};

/** The tabs of the Nodes page: the list, and with a cluster the cluster views. */
export function nodesTabs(tab: NodesTab | null, clustered: boolean): NodesTabItem[] {
  const tabs: NodesTabItem[] = [{ key: 'nodes', label: 'Nodes', href: '#/nodes', active: tab === null }];
  if (clustered) for (const t of NODES_CLUSTER_TABS) tabs.push({ key: t, label: NODES_TAB_LABEL[t], href: `#/nodes/${t}`, active: tab === t });
  return tabs;
}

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
  // One transcoding profile: `/settings/transcoding/<id>`.
  if (section.key === 'transcoding' && sub) return { section: 'transcoding', sub: decodeURIComponent(sub) };
  const known = section.sub?.some((v) => v.key === sub);
  return { section: section.key, sub: known ? sub : null };
}
