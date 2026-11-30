// The navigation model of the dashboard: the sections of the icon rail, and the tabs under the
// title of each section. Pure data and small helpers; the components read the router state and
// pass it in.

import { sectionOf, type SectionKey } from './settings';

export type RailKey = 'streams' | 'statistics' | 'config' | 'adapters' | 'mosaic' | 'epg' | 'cas' | 'logs' | 'servers';

export interface RailItem {
  key: RailKey;
  label: string;
  icon: string;
  href: string;
  /** Router paths that belong to the section (the item is lit on them). */
  paths: string[];
  /** Only listed when `ui.servers` has entries. */
  servers?: boolean;
}

export const RAIL: RailItem[] = [
  { key: 'streams', label: 'Streams', icon: 'streams', href: '#/streams', paths: ['/streams', '/multiplexes', '/transcoders'] },
  { key: 'statistics', label: 'Statistics', icon: 'chart', href: '#/overview', paths: ['/overview', '/sessions'] },
  { key: 'config', label: 'Config', icon: 'gear', href: '#/settings', paths: ['/settings'] },
  { key: 'adapters', label: 'DVB adapters', icon: 'adapter', href: '#/adapters', paths: ['/adapters'] },
  { key: 'mosaic', label: 'Mosaic', icon: 'grid', href: '#/mosaic', paths: ['/mosaic'] },
  { key: 'epg', label: 'EPG', icon: 'epg', href: '#/epg', paths: ['/epg'] },
  { key: 'cas', label: 'CAS', icon: 'key', href: '#/cas', paths: ['/cas'] },
  { key: 'logs', label: 'Logs', icon: 'logs', href: '#/logs', paths: ['/logs'] },
  { key: 'servers', label: 'Servers', icon: 'system', href: '#/servers', paths: ['/servers'], servers: true },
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

/** Tabs of the Streams section: shown on the stream and multiplex lists. */
export function streamsTabs(path: string): NavTab[] {
  return [
    { key: 'streams', label: 'Streams', href: '#/streams', active: path === '/streams' },
    { key: 'multiplexes', label: 'Multiplexes', href: '#/multiplexes', active: path === '/multiplexes' },
    { key: 'transcoders', label: 'Transcoders', href: '#/transcoders', active: path === '/transcoders' },
    { key: 'adapters', label: 'DVB adapters', href: '#/adapters', active: false },
  ];
}

/** Tabs of the Statistics section. */
export function statisticsTabs(path: string, sessionsTab: 'live' | 'statistics'): NavTab[] {
  return [
    { key: 'overview', label: 'Overview', href: '#/overview', active: path === '/overview' },
    { key: 'live', label: 'Live sessions', href: '#/sessions', active: path === '/sessions' && sessionsTab === 'live' },
    { key: 'statistics', label: 'Statistics', href: '#/sessions/statistics', active: path === '/sessions' && sessionsTab === 'statistics' },
  ];
}

/** The top tabs of the Config section and the settings categories each one holds. */
export const CONFIG_TABS: { key: string; label: string; sections: SectionKey[]; admin?: boolean }[] = [
  { key: 'settings', label: 'Settings', sections: ['general', 'http', 'rtmp', 'logging', 'servers', 'system'] },
  { key: 'auth', label: 'Auth', sections: ['access', 'users', 'tokens'] },
  { key: 'events', label: 'Events / webhooks', sections: ['monitoring'] },
  { key: 'integrations', label: 'Integrations', sections: ['epg', 'cas'] },
  { key: 'editor', label: 'Config editor', sections: ['json'] },
  { key: 'versions', label: 'Versions', sections: ['versions'], admin: true },
  { key: 'import', label: 'Import', sections: ['import'], admin: true },
  { key: 'audit', label: 'Audit log', sections: ['audit'], admin: true },
];

export function configTabOf(section: SectionKey) {
  return CONFIG_TABS.find((t) => t.sections.includes(section));
}

export function configTabs(section: SectionKey, canAdmin: boolean): NavTab[] {
  const current = configTabOf(section)?.key;
  return CONFIG_TABS.filter((t) => !t.admin || canAdmin).map((t) => ({
    key: t.key,
    label: t.label,
    href: `#/settings/${t.sections[0]}`,
    active: t.key === current,
  }));
}

/** The settings categories of the tab that holds `section` (more than one: a second row of links). */
export function configCategories(section: SectionKey, canAdmin: boolean): { key: SectionKey; label: string; href: string; active: boolean }[] {
  const tab = configTabOf(section);
  if (!tab) return [];
  return tab.sections
    .flatMap((key) => {
      const s = sectionOf(key);
      return s && (!s.admin || canAdmin) ? [{ key: s.key, label: s.label, href: `#/settings/${s.key}`, active: s.key === section }] : [];
    });
}
