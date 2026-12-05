// The Settings area: its categories and which part of the config each form edits. The forms are
// drawn from the config schema (see form/Field.svelte), so a new setting of an object listed here
// appears by itself. A group names an object of the config (`path`, empty for the top level) and,
// when it only shows some of its keys, which (`only`). The e2e test checks that every key of
// these objects is claimed by some group, so none gets lost.
//
// No imports: the Playwright tests load this file too.

export type SectionKey =
  | 'general'
  | 'network'
  | 'tls'
  | 'defaults'
  | 'dvb'
  | 'epg'
  | 'access'
  | 'drm'
  | 'link'
  | 'cluster'
  | 'alerts'
  | 'hooks'
  | 'storage'
  | 'system'
  | 'transcoding'
  | 'features'
  | 'optimize'
  | 'backup';

export interface Group {
  /** Object of the config, `a.b` for a nested one; empty for the top level. */
  path: string;
  title?: string;
  intro?: string;
  /** The keys to draw; all of them when absent. */
  only?: string[];
  /**
   * Settings most people never change. With `parent` (the title of another group of the same
   * section) they sit under that group's "More options"; without, the group is a section of its
   * own whose settings wait under "More options".
   */
  advanced?: boolean;
  /** Title of the group whose "More options" holds this advanced group. */
  parent?: string;
  /** A live block drawn inside the group's section, above its fields (the state that belongs to the settings). */
  lead?: LeadKey;
  /**
   * An advanced group of its own (no `parent`) whose settings are all expert ones: the section shows
   * its title and sentence, and the settings wait under the section's own "More options".
   */
  collapsed?: boolean;
  /**
   * A group that is one list of entries: while the list is empty the section shows this empty state
   * (and nothing else but the list's own Add button) instead of "No entries yet".
   */
  empty?: EmptyList;
  /** A second line under the intro that points to other sections ("Events go to Alerts"). */
  see?: SeeAlso;
}

/** A line that sends the reader to other sections of Settings: `before`, then the links. */
export interface SeeAlso {
  before: string;
  links: { label: string; section: SectionKey; after?: string }[];
}

/** The empty state of a list of entries in a form section (see Group.empty). */
export interface EmptyList {
  art: 'softcams' | 'drm';
  title: string;
  text: string;
}

/** Live blocks a group can lead with (see Group.lead). */
export type LeadKey = 'updates' | 'hardware' | 'geoip' | 'hooks';

/** A live block drawn above the form of a section (state that sits next to the setting it belongs to). */
export type BlockKey = 'alertrules' | 'users' | 'tokens' | 'viewer-tokens' | 'cas-live' | 'host' | 'link' | 'cluster' | 'drm' | 'tls';

export interface Section {
  key: SectionKey;
  label: string;
  /** Heading and context line of the view. */
  title: string;
  context: string;
  /** `form` views are drawn from the schema; `page` views are pages of their own (with `sub`). */
  kind: 'form' | 'page';
  /** Only administrators see the section. */
  admin?: boolean;
  groups?: Group[];
  /** Blocks above the form, in order. */
  blocks?: BlockKey[];
  /** Top-level config keys the blocks edit (they have no group): they still belong to this section. */
  owns?: string[];
  /** A form section that draws its groups itself (a table and pages of its own instead of one long form). */
  view?: 'epg';
  /** Views of a `page` section: one sub-view each, under `#/settings/<key>/<sub>`. */
  sub?: { key: string; label: string; admin?: boolean }[];
}

// One place per setting (plan 3.3): the test in e2e/settings.spec.ts checks that every key of the
// config objects below is claimed by exactly one group of one section, so none gets lost or shows
// twice. A key that no group names (a setting added to the schema later) falls to the last group
// of its object (see keysFor), so it shows up by itself until someone files it properly.
export const MENU: { title: string; sections: Section[] }[] = [
  {
    title: 'Settings',
    sections: [
      {
        key: 'general',
        label: 'General',
        title: 'General',
        context: 'Whether the config can be changed here, and where gammity keeps its data.',
        kind: 'form',
        groups: [
          { path: 'settings', title: 'Server', intro: 'Whether the dashboard and the API may change the config file, and where gammity keeps the files it makes itself.', only: ['config_writable', 'data_dir'] },
          { path: 'ui', title: 'Saving changes', intro: 'What happens when you press Save: save at once with an Undo, or first show what changes.', only: ['review_changes'] },
          { path: 'settings', title: 'Preview', intro: 'The live pictures of the channels on the overview and in the lists. Each picture is decoded by ffmpeg.', only: ['preview_concurrency'], advanced: true },
        ],
      },
      {
        key: 'network',
        label: 'Network',
        title: 'Network',
        context: 'Where the dashboard, API, playback and publishers connect, and who may call them from another origin.',
        kind: 'form',
        groups: [
          { path: 'http', title: 'Listeners', intro: 'The addresses and ports where the dashboard, the API and HTTP playback answer, and what each one serves. Moving or removing the listener this dashboard is served from cuts you off until the config file is fixed on the host.', only: ['listeners'] },
          {
            path: 'rtmp',
            title: 'RTMP server',
            intro: 'Without a listener the RTMP server is off. Add TLS for RTMPS; plain RTMP sends the stream key in clear text.',
            only: ['listeners'],
          },
          {
            path: 'rtsp',
            title: 'RTSP server',
            intro: 'Without a listener the RTSP server is off. Players open rtsp://host:port/<name> of an RTSP output; add TLS for RTSPS.',
            only: ['listeners'],
          },
          {
            path: 'webrtc',
            title: 'WebRTC server',
            intro: 'Runs while a stream has a WebRTC (WHEP) output. Open this UDP port in the firewall; behind NAT, enter the public address viewers reach. A TCP port helps viewers on networks that block UDP.',
            only: ['listen', 'tcp_listen', 'public_ips', 'stun_server'],
          },
          { path: 'srt', title: 'SRT', intro: 'One port for all SRT outputs; callers pick the stream by stream id.', only: ['port'] },
          { path: 'srt', title: 'Shared SRT port', only: ['interface', 'ip_version', 'link_local', 'default_stream'], advanced: true, parent: 'SRT' },
          { path: 'http', title: 'Playlist', intro: 'An M3U playlist of the streams that players and middleware can load.', only: ['playlist'] },
          { path: 'http', title: 'Cross-origin and proxies', intro: 'Reverse proxies in front of gammity, and which other websites may call the API or embed the player.', only: ['trusted_proxies', 'cors_origins', 'embed_origins', 'metrics_public'], advanced: true, parent: 'Listeners' },
          { path: 'rtmp', title: 'RTMP publishing', only: ['app', 'max_connections', 'max_connections_per_ip'], advanced: true, parent: 'RTMP server' },
          { path: 'webrtc', title: 'WebRTC viewers', only: ['max_sessions', 'max_sessions_per_ip'], advanced: true, parent: 'WebRTC server' },
          {
            path: 'webrtc',
            title: 'STUN and TURN for viewers',
            intro: 'Servers the player uses to reach gammity from behind strict NAT or firewalls. A TURN server with a shared secret (coturn use-auth-secret, eturnal) gets short-lived credentials per viewer.',
            only: ['ice_servers'],
            advanced: true,
            parent: 'WebRTC server',
          },
          { path: 'rtsp', title: 'RTSP playback', only: ['max_connections', 'max_connections_per_ip', 'session_timeout_s', 'udp_port_min', 'udp_port_max'], advanced: true, parent: 'RTSP server' },
          { path: 'settings', title: 'Network tuning', intro: 'How gammity reads and sends packets on the network. The defaults suit almost every host; change them only when Optimize advises it.', only: ['net', 'udp_flush_ms', 'udp_read_ms', 'http_flush_ms', 'flush_ms'], advanced: true, collapsed: true },
        ],
      },
      {
        key: 'tls',
        label: 'HTTPS',
        title: 'HTTPS & certificates',
        context: "HTTPS for the dashboard, the API and playback: the certificate of each listener, uploads and Let's Encrypt.",
        kind: 'page',
        admin: true,
        blocks: ['tls'],
      },
      {
        key: 'defaults',
        label: 'Stream defaults',
        title: 'Stream defaults',
        context: 'What every stream does unless it says otherwise: when to fail over, what to watch for.',
        kind: 'form',
        groups: [
          { path: 'settings', title: 'Failover', intro: 'When a stream switches to its next input, and when it goes back. A stream can set its own on its Inputs tab.', only: ['failover'] },
          {
            path: 'settings',
            title: 'Service provider',
            intro: 'The provider name receivers show next to every channel. A stream can set its own on its Processing tab; empty keeps the provider from the input.',
            only: ['service'],
          },
          { path: 'settings', title: 'Quality monitoring', intro: 'What gammity checks in the picture and sound of every stream, such as a frozen or black picture and silence, and when that counts as a problem.', only: ['quality'] },
          { path: 'settings', title: 'Subtitles', intro: 'Turning DVB bitmap subtitles into text with OCR, for outputs that need text subtitles.', only: ['subtitles'], advanced: true },
          { path: 'settings', title: 'Ad breaks', intro: 'Whether operators may start and end an ad break by hand on a stream page.', only: ['manual_ad_breaks'], advanced: true },
        ],
      },
      {
        key: 'dvb',
        label: 'DVB & CAS',
        title: 'DVB & CAS',
        context: 'Can the softcams descramble, and what do channels use by default? Live state sits next to each setting.',
        kind: 'form',
        blocks: ['cas-live'],
        groups: [
          {
            path: '',
            title: 'Global descrambling',
            intro: 'Used by every input that sets none of its own (and, for a DVB input, whose adapter sets none). Pick the type here; an input or adapter can follow it, pick another, or choose None.',
            only: ['descramble'],
          },
          {
            path: '',
            title: 'Softcams',
            intro: 'The card servers (newcamd) that supply the keys to descramble channels.',
            only: ['softcam'],
            empty: { art: 'softcams', title: 'No softcams yet.', text: 'A softcam is a card server that delivers control words. Add one, then pick it in the descrambling of an input.' },
          },
          { path: '', title: 'CA systems (Simulcrypt)', intro: 'Connections to a conditional access system, for scrambling the streams gammity sends out.', only: ['cas'], advanced: true },
        ],
      },
      {
        key: 'epg',
        label: 'EPG',
        title: 'EPG',
        context: 'Where each guide comes from and what gammity publishes from it.',
        kind: 'form',
        // Drawn by pages/EpgSettings.svelte: a table of guide sources, one page per source. The
        // exports are edited on the page of the source they publish (`published as`), not in a list of their own.
        view: 'epg',
        groups: [
          { path: 'epg', title: 'Guide sources and what they are published as', only: ['sources', 'exports'] },
          { path: 'epg', title: 'Defaults', only: ['defaults'], advanced: true },
          { path: 'epg', title: 'Channel id mapping', only: ['id_map'], advanced: true },
        ],
      },
      {
        key: 'access',
        label: 'Access',
        title: 'Access',
        context: 'Who may sign in, watch and publish.',
        kind: 'form',
        blocks: ['users', 'tokens', 'viewer-tokens'],
        owns: ['users', 'api_tokens'],
        groups: [
          { path: 'auth', title: 'Two-factor sign-in', intro: 'Ask for a code from an authenticator app at sign-in. Everyone may turn it on for their own account; this decides who has to.', only: ['require_2fa'] },
          { path: 'auth', title: 'Remembered browsers', intro: 'How many days a browser where someone ticked Keep me signed in comes back without the password, counted from its last visit; also after a restart. 0 turns the option off. A new password, another role or a removed user ends it at once.', only: ['remember_days'] },
          { path: 'auth', title: 'Playback access', intro: 'The default for every stream. A stream can override it on its own Access tab.', only: ['play'] },
          { path: 'auth', title: 'Publishing access', intro: 'Who may send a stream to an SRT listener input. An input can override it.', only: ['publish'] },
          {
            path: 'settings',
            title: 'Known clients',
            intro: 'Name the machines that pull streams, by IP address or network and/or by the user agent they send, so the sessions show who fetches what (a transcoder, a DVR server). Nothing changes on those machines. The first entry that matches names the client. Changes apply at once, to sessions that are already open too.',
            only: ['known_clients'],
          },
          {
            path: 'settings',
            title: 'Known players',
            intro: 'Name players by their user agent and/or IP address, so the sessions show which app or box plays a stream (for example VLC, ExoPlayer, a set-top box). A user agent matches when it contains one of the texts, ignoring case. A player parameter on the play URL (?player=Living room) names the player directly and wins. For information only.',
            only: ['known_players'],
          },
          { path: 'auth', title: 'Access backends', intro: 'External services that decide per viewer or sender whether access is allowed. A playback or publishing policy names one.', only: ['backends'], advanced: true, parent: 'Playback access' },
          { path: 'auth', title: 'Dashboard sessions', intro: 'How long a sign-in to the dashboard lasts, and how many sign-in attempts an address may make.', only: ['login_rate_limit', 'session_ttl_s'], advanced: true },
        ],
      },
      {
        key: 'drm',
        label: 'DRM',
        title: 'DRM',
        context: 'Where encrypted HLS (fMP4) and DASH outputs get their content keys, and whether the key providers answer.',
        kind: 'form',
        blocks: ['drm'],
        groups: [
          {
            path: 'drm',
            title: 'Key providers',
            intro: 'An output picks one provider by its id, in the DRM block of its settings. Secrets show as *** and stay as they are unless you type over them.',
            only: ['providers'],
            empty: { art: 'drm', title: 'No key providers yet.', text: 'A key provider gives the content keys for encrypted HLS and DASH outputs: fixed keys, or a DRM service.' },
          },
        ],
      },
      {
        key: 'link',
        label: 'Link & cluster',
        title: 'Link & cluster',
        context: 'Share streams with other gammity servers, take streams from them, and run several servers as one cluster.',
        kind: 'form',
        // Peers, upstreams and mirror rules are managed on the Nodes pages; the block above the form points
        // there. The form below keeps the link id, the address and SRT.
        blocks: ['link', 'cluster'],
        groups: [
          { path: 'link', title: 'Link', intro: 'The name of this server towards linked servers, the address they reach it at, and how they may pull streams over SRT. Everything fills itself in; type only to change it.', only: ['id', 'advertise', 'srt', 'srt_passphrase'] },
          { path: 'link', title: 'SRT port (automatic when empty)', intro: 'One UDP port serves every stream, because a caller names the stream it wants; without a port gammity picks one and tells the other servers.', only: ['srt_port'], advanced: true, parent: 'Link' },
          { path: 'settings', title: 'Alignment defaults', intro: 'The delays and limits every stream with Align across servers starts from. A stream can set its own on its Settings tab.', only: ['align'], advanced: true },
        ],
      },
      {
        key: 'alerts',
        label: 'Alerts',
        title: 'Alerts',
        context: 'Rules that raise alerts, and where alerts and metrics go: Slack, Teams, Telegram, e-mail, PagerDuty, Opsgenie, a webhook, InfluxDB or Zabbix.',
        kind: 'form',
        // The rules are drawn by the block above the form (their live state sits next to each rule).
        blocks: ['alertrules'],
        groups: [
          { path: 'monitoring', title: 'Exporters', intro: 'Alerts go to Slack, Microsoft Teams, Telegram, e-mail, PagerDuty, Opsgenie or a webhook, metrics to InfluxDB or Zabbix. Each exporter runs on its own and never slows a stream down.', only: ['exporters'] },
          {
            path: 'monitoring',
            title: 'Certificate expiry',
            intro: 'How many days before the HTTPS certificate of a listener expires an alert goes out (once more when it has expired). 0 turns it off.',
            only: ['tls_expiry_days'],
          },
          {
            path: 'monitoring',
            title: 'TR 101 290 alerts',
            intro: 'How many TR 101 290 errors of a priority in one minute, on a stream or one of its inputs, send an alert. 0 turns it off; priority 3 is off by default because many IP streams carry no DVB service information.',
            only: ['tr101290'],
          },
          { path: 'monitoring', title: 'Dashboard link', intro: 'The address of this dashboard, put in alerts so a click opens the stream.', only: ['dashboard_url'], advanced: true, parent: 'Exporters' },
        ],
      },
      {
        key: 'hooks',
        label: 'Hooks',
        title: 'Hooks',
        context: 'Your own code that gammity asks for an input address or an output key, to check a change or for a programme guide, and that is told about viewer sessions.',
        kind: 'form',
        groups: [
          {
            path: 'hooks',
            title: 'Hook endpoints',
            intro: 'Your own code, at an address or as a local script, that gammity asks at fixed moments: to get the real address of an input or the address and key of a push output, to check a change before it is saved, or to fetch a programme guide; it can also be sent the viewer sessions, for billing or audience figures. A hook never slows a stream down.',
            see: {
              before: 'To be told about events, see',
              links: [
                { label: 'Alerts', section: 'alerts', after: '. To decide who may watch or publish, see' },
                { label: 'Access', section: 'access', after: '.' },
              ],
            },
            only: ['endpoints'],
            lead: 'hooks',
          },
          {
            path: 'settings',
            title: 'Local scripts',
            intro: 'Whether hooks may run a script from a folder on this server. The switch is set in the config file only.',
            only: ['hook_scripts'],
          },
        ],
      },
      {
        key: 'storage',
        label: 'Storage & DVR',
        title: 'Storage & DVR',
        context: 'What gammity records and how long it keeps it.',
        kind: 'form',
        groups: [
          // Recording is one object of the config (`settings.dvr`) drawn as three sections, one column each.
          { path: 'settings.dvr', title: 'Where recordings are kept', intro: 'The folder the archives are written to, and where clip exports are built. Each stream turns recording on and sets its own archive length.', only: ['dir', 'export_tmp_dir'] },
          { path: 'settings.dvr', title: 'How much disk recordings may use', intro: 'All archives together stay below the size limit and leave some disk free; the oldest recordings go first.', only: ['max_size_gb', 'min_free_gb', 'on_full'] },
          { path: 'settings.dvr', title: 'Catch-up and clip export', intro: 'The catch-up addresses players use, and how many clip exports may be built at once.', only: ['flussonic_urls', 'max_exports'] },
          { path: 'settings.dvr', title: 'Writing and mirroring', intro: 'How the archives are written to disk, and how fast a server may copy archives from another one.', only: ['io_threads', 'sync_mbps'], advanced: true, collapsed: true },
          { path: 'settings', title: 'Session records', intro: 'One record per finished viewer session, for the Sessions page and the statistics.', only: ['sessions'] },
          { path: 'settings.geoip', title: 'Viewer countries', intro: 'Off by default. When you turn it on, gammity downloads a free country database (DB-IP) and renews it every month, shows the country of each viewer on the Sessions page and counts viewers per country. It never decides who may watch.', only: ['enabled'], lead: 'geoip' },
          { path: 'settings.geoip', title: 'Country database', intro: 'Use a database file of your own (.mmdb, MaxMind format), or download from another address, for example a MaxMind link with your key. Leave both empty for the free DB-IP database. Only used when the lookup above is on.', only: ['path', 'url'], advanced: true, parent: 'Viewer countries' },
          { path: 'settings', title: 'Media library', intro: 'Pictures and videos for fallbacks, kept in the data directory. Manage the files on the Media page.', only: ['media'] },
          { path: 'settings', title: 'Retention', intro: 'How long earlier config versions and the audit log are kept.', only: ['config_history', 'audit'], advanced: true },
        ],
      },
      {
        key: 'system',
        label: 'System',
        title: 'System',
        context: 'This server, its updates and transcoding hardware, and logging.',
        kind: 'form',
        blocks: ['host'],
        groups: [
          // The sections run top to bottom: this server (block), updates, transcoding hardware, logging, other dashboards; the advanced ones follow.
          { path: 'settings', title: 'Updates', intro: 'The running version, the newest release and the one step to take, with the settings behind it.', only: ['update_check'], lead: 'updates' },
          { path: 'settings', title: 'Update options', intro: 'The same switches as above, kept here with the rest of the config: updates from the dashboard and pre-releases.', only: ['update'], advanced: true, parent: 'Updates' },
          { path: 'settings', title: 'Transcoding hardware', intro: 'The ffmpeg gammity runs, the GPUs it can encode on, and how many processes and GPU sessions transcoding may use.', only: ['ffmpeg_path', 'transcoding'], lead: 'hardware' },
          { path: 'logging', title: 'Logging', intro: 'How much gammity logs, in which format and where it goes. The level and format apply at once, without a restart.' },
          { path: 'ui', title: 'Other dashboards', intro: 'Other gammity servers this dashboard can show. They are listed on the Nodes page.', only: ['servers'] },
          { path: 'settings', title: 'Performance', intro: 'Worker threads and buffer sizes. Change them only when Optimize advises it; they apply after a restart.', only: ['threads', 'source_bus_chunks', 'stream_bus_chunks'], advanced: true, collapsed: true },
          { path: 'settings', title: 'ClearKey test licences', intro: 'Hands out content keys of outputs that signal ClearKey, for testing players. Keep it limited to trusted addresses.', only: ['clearkey_licence'], advanced: true },
        ],
      },
      {
        key: 'transcoding',
        label: 'Transcoding profiles',
        title: 'Transcoding profiles',
        context: 'Saved transcoding settings that streams share.',
        kind: 'page',
        owns: ['transcode_profiles'],
      },
      {
        key: 'features',
        label: 'Features',
        title: 'Features',
        context: 'Parts of the dashboard you can show or hide. Switching one only changes what the dashboard shows; no stream is touched.',
        kind: 'form',
        groups: [
          {
            path: 'ui',
            title: 'Dashboard features',
            intro: 'Parts of the dashboard you can show or hide; streams are not affected.',
            only: ['features'],
          },
        ],
      },
      {
        key: 'optimize',
        label: 'Optimize',
        title: 'Optimize',
        context: 'Whether this host is set up well for gammity, and what to change.',
        kind: 'page',
      },
      {
        key: 'backup',
        label: 'Backup & history',
        title: 'Backup & history',
        context: 'The config file and its history.',
        kind: 'page',
        sub: [
          { key: 'versions', label: 'Versions', admin: true },
          { key: 'audit', label: 'Audit log', admin: true },
          { key: 'json', label: 'Raw config (JSON)' },
        ],
      },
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
  // A group on a deeper path (`settings.geoip`) claims that child key of this path, so the leftover keys below never repeat it.
  const prefix = group.path + '.';
  for (const g of SECTIONS.flatMap((s) => s.groups ?? [])) {
    if (g.path.startsWith(prefix)) named.add(g.path.slice(prefix.length).split('.')[0]);
  }
  const hidden = HIDDEN_KEYS[group.path] ?? [];
  const keys = group.only.filter((k) => allKeys.includes(k));
  if (group.path !== '' && same[same.length - 1] === group) keys.push(...allKeys.filter((k) => !named.has(k) && !hidden.includes(k)));
  return keys;
}

/**
 * The cluster settings as a form of their own on the Settings tab of the Nodes page: nodes and groups,
 * balancer and scheduler, the standby pair, and the rest under Advanced. It is not in the menu:
 * Settings, Link & cluster keeps the same keys, so either place edits them. Mirror rules, peers and
 * upstreams are on the Nodes pages.
 */
export const CLUSTER_SECTION: Section = {
  key: 'cluster',
  label: 'Cluster',
  title: 'Cluster settings',
  context: 'The nodes and groups of the cluster and how work is placed and balanced.',
  kind: 'form',
  groups: [
    { path: 'cluster', title: 'This node', intro: 'Which node of the cluster this is. Add, edit and remove nodes on the Nodes page.', only: ['id'] },
    { path: 'cluster', title: 'Groups', intro: 'Sets of nodes that share roles. A role of a group must be held by every member.', only: ['groups'] },
    { path: 'cluster', title: 'Placement and balancing', intro: 'Which node runs which stream, and how viewers are spread over the nodes.', only: ['scheduler', 'balancer'] },
    { path: 'cluster', title: 'Recordings', intro: 'What a server does when a viewer asks for a recording it does not hold, but another server does. Fetching it through the server is the default.', only: ['dvr_fallback'] },
    { path: 'cluster', title: 'Hot standby', intro: 'Two nodes that run every stream warm. Exclusive with placement and the controller role.', only: ['standby'] },
    {
      path: 'cluster',
      title: 'Security, timing and transport',
      intro: 'The secret the cluster starts with (gammity rotates the key by itself afterwards), how fast a node counts as gone, and how streams travel between nodes.',
      advanced: true,
      only: ['secret', 'tls', 'allow_plaintext', 'dead_after_ms', 'lease_ms', 'transport', 'transport_rules', 'srt_latency_ms', 'sync'],
    },
  ],
};

/**
 * Keys the forms never draw: still valid in the config file, but managed by gammity itself. The
 * cluster key is rotated automatically, so the secrets of a rotation by hand stay out of sight.
 */
export const HIDDEN_KEYS: Record<string, string[]> = {
  // The node list is managed on the Nodes pages, not as a raw list here.
  cluster: ['previous_secret', 'next_secret', 'nodes'],
  // Peers, upstreams and mirror rules are managed in the Link block above the form (drawers), not as raw lists.
  link: ['peers', 'upstreams', 'mirrors'],
  // Drawn by the alert rules block, not by the form.
  monitoring: ['rules'],
};

/** The objects of the config the forms are responsible for; every key of them must be in a group. */
export const COVERED_OBJECTS = ['settings', 'http', 'auth', 'logging', 'epg', 'monitoring', 'ui', 'rtmp', 'rtsp', 'webrtc', 'srt', 'link', 'cluster', 'drm', 'hooks'];

/** Top-level keys that have a home in a section on their own (a list, or a block with its own page). */
export const COVERED_TOP_LEVEL = ['users', 'api_tokens', 'cas', 'softcam', 'descramble'];

/** The sections whose forms or blocks edit the top-level key `key`. */
export function homesOfTopLevel(key: string): SectionKey[] {
  return SECTIONS.filter((s) => (s.owns ?? []).includes(key) || (s.groups ?? []).some((g) => g.path === '' && (g.only ?? []).includes(key))).map((s) => s.key);
}
