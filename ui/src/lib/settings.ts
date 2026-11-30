// The Settings area: its categories and which part of the config each form edits. The forms are
// drawn from the config schema (see form/Field.svelte), so a new setting of an object listed here
// appears by itself. A group names an object of the config (`path`, empty for the top level) and,
// when it only shows some of its keys, which (`only`). The e2e test checks that every key of
// these objects is claimed by some group, so none gets lost.
//
// No imports: the Playwright tests load this file too.

export type SectionKey =
  | 'general'
  | 'http'
  | 'rtmp'
  | 'logging'
  | 'access'
  | 'users'
  | 'tokens'
  | 'epg'
  | 'monitoring'
  | 'cas'
  | 'servers'
  | 'system'
  | 'import'
  | 'audit'
  | 'versions'
  | 'json';

export interface Group {
  /** Object of the config, `a.b` for a nested one; empty for the top level. */
  path: string;
  title?: string;
  intro?: string;
  /** The keys to draw; all of them when absent. */
  only?: string[];
}

export interface Section {
  key: SectionKey;
  label: string;
  /** Heading and context line of the page. */
  title: string;
  context: string;
  /** `form` pages are drawn from the schema; the others are pages of their own. */
  kind: 'form' | 'page';
  /** Only administrators see the category. */
  admin?: boolean;
  groups?: Group[];
}

export const MENU: { title: string; sections: Section[] }[] = [
  {
    title: 'Server',
    sections: [
      {
        key: 'general',
        label: 'General',
        title: 'General',
        context: 'Process-wide settings: buffers, threads, paths and the failover defaults.',
        kind: 'form',
        groups: [{ path: 'settings' }],
      },
      {
        key: 'http',
        label: 'HTTP and TLS',
        title: 'HTTP and TLS',
        context: 'Where the dashboard, API and playback listen, and who may call them from another origin.',
        kind: 'form',
        groups: [
          { path: 'http', title: 'Listeners', only: ['listeners'] },
          { path: 'http', title: 'Network', only: ['trusted_proxies', 'cors_origins', 'metrics_public'] },
          { path: 'http', title: 'Playlist', only: ['playlist'] },
        ],
      },
      {
        key: 'rtmp',
        label: 'RTMP server',
        title: 'RTMP server',
        context: 'Where publishers (OBS, encoders) send to. Inputs of type RTMP register a publish name on it.',
        kind: 'form',
        groups: [
          { path: 'rtmp', title: 'Listeners', intro: 'Without a listener the RTMP server is off. Add TLS for RTMPS; plain RTMP sends the stream key in clear text.', only: ['listeners'] },
          { path: 'rtmp', title: 'Publishing', only: ['app', 'max_connections', 'max_connections_per_ip'] },
        ],
      },
      {
        key: 'logging',
        label: 'Logging',
        title: 'Logging',
        context: 'What gammity logs and where it goes.',
        kind: 'form',
        groups: [{ path: 'logging' }],
      },
    ],
  },
  {
    title: 'Access',
    sections: [
      {
        key: 'access',
        label: 'Access control',
        title: 'Access control',
        context: 'Who may watch and publish, which tokens are revoked and which backends decide.',
        kind: 'form',
        groups: [
          { path: 'auth', title: 'Playback', intro: 'The default for every stream. A stream can override it on its own Access tab.', only: ['play'] },
          { path: 'auth', title: 'Publishing', only: ['publish'] },
          { path: 'auth', title: 'Access backends', only: ['backends'] },
          {
            path: '',
            title: 'Packages',
            intro: 'Give a package (subscription group) a name and country rules. Streams join a package on their Access tab. Country rules need a GeoIP database under General.',
            only: ['packages'],
          },
          { path: 'auth', title: 'Revoked tokens', only: ['token_deny'] },
          { path: 'auth', title: 'Dashboard sessions', only: ['login_rate_limit', 'session_ttl_s'] },
        ],
      },
      {
        key: 'users',
        label: 'Users',
        title: 'Users',
        context: 'Who can sign in to the dashboard.',
        kind: 'page',
        admin: true,
      },
      {
        key: 'tokens',
        label: 'API tokens',
        title: 'API tokens',
        context: 'Tokens for scripts and other dashboards. Create one with gammity token create; the config keeps only its hash.',
        kind: 'form',
        groups: [{ path: '', only: ['api_tokens'] }],
      },
    ],
  },
  {
    title: 'Integrations',
    sections: [
      {
        key: 'epg',
        label: 'EPG sources and exports',
        title: 'EPG sources and exports',
        context: 'Where programme data comes from and which files and feeds it goes to.',
        kind: 'form',
        groups: [
          { path: 'epg', title: 'Sources', only: ['sources'] },
          { path: 'epg', title: 'Exports', only: ['exports'] },
          { path: 'epg', title: 'Defaults', only: ['defaults'] },
          { path: 'epg', title: 'Channel id mapping', only: ['id_map'] },
        ],
      },
      {
        key: 'monitoring',
        label: 'Monitoring',
        title: 'Monitoring',
        context: 'Send metrics to InfluxDB or Zabbix, and alerts to a webhook, Slack, Telegram or e-mail.',
        kind: 'form',
        groups: [{ path: 'monitoring' }],
      },
      {
        key: 'cas',
        label: 'Conditional access',
        title: 'Conditional access',
        context: 'Softcams descramble inputs. CA systems scramble streams and multiplex services with Simulcrypt.',
        kind: 'form',
        groups: [
          { path: '', title: 'Softcams', only: ['softcam'] },
          { path: '', title: 'CA systems', only: ['cas'] },
        ],
      },
      {
        key: 'servers',
        label: 'Dashboard servers',
        title: 'Dashboard servers',
        context: 'Other gammity servers this dashboard can show.',
        kind: 'form',
        groups: [{ path: 'ui' }],
      },
    ],
  },
  {
    title: 'Tools',
    sections: [
      { key: 'system', label: 'System', title: 'System', context: 'The host, the process and the listeners.', kind: 'page' },
      {
        key: 'import',
        label: 'Import',
        title: 'Import from Astra',
        context: 'Convert a Cesbo Astra configuration into gammity streams, adapters and softcams.',
        kind: 'page',
        admin: true,
      },
      {
        key: 'audit',
        label: 'Audit log',
        title: 'Audit log',
        context: 'Who changed what, when and from where.',
        kind: 'page',
        admin: true,
      },
      {
        key: 'versions',
        label: 'Versions',
        title: 'Config versions',
        context: 'Earlier versions of the config, to compare and restore.',
        kind: 'page',
        admin: true,
      },
      { key: 'json', label: 'Raw JSON', title: 'Raw JSON', context: 'The whole config as JSON, for what the forms do not cover.', kind: 'page' },
    ],
  },
];

export const SECTIONS: Section[] = MENU.flatMap((m) => m.sections);

export function sectionOf(key: string): Section | undefined {
  return SECTIONS.find((s) => s.key === key);
}

/** Top-level keys of the config a form section edits. */
export function managedKeys(section: Section): string[] {
  const keys = new Set<string>();
  for (const g of section.groups ?? []) {
    if (g.path === '') for (const k of g.only ?? []) keys.add(k);
    else keys.add(g.path.split('.')[0]);
  }
  return [...keys];
}

/**
 * The keys a group draws, out of the keys of its object. Keys that no group names (a setting
 * added to the schema later) go to the last group of that object, so they show up by themselves.
 * The top level is not completed this way: streams, adapters and so on have their own pages.
 */
export function keysFor(group: Group, allKeys: string[]): string[] {
  if (!group.only) return allKeys;
  const same = SECTIONS.flatMap((s) => s.groups ?? []).filter((g) => g.path === group.path);
  const named = new Set(same.flatMap((g) => g.only ?? []));
  const keys = group.only.filter((k) => allKeys.includes(k));
  if (group.path !== '' && same[same.length - 1] === group) keys.push(...allKeys.filter((k) => !named.has(k)));
  return keys;
}

/** The objects of the config the forms are responsible for; every key of them must be in a group. */
export const COVERED_OBJECTS = ['settings', 'http', 'auth', 'logging', 'epg', 'monitoring', 'ui', 'rtmp'];
