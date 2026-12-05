// What the settings of a stream show first for each kind of input and output; the rest of a type's
// settings sit under "More options". Keys not listed here still appear there, so a setting of
// the schema is never unreachable.

import type { SchemaModel, Node } from '../schema';
import { isTypeId, typeBase, uniqueId } from '../ids';
import { prefillDefaults } from '../defaults';

export const PRIMARY: Record<string, string[]> = {
  'Input:udp': ['id', 'address', 'port', 'source', 'interface', 'priority', 'pnr', 'rtp', 'descramble', 't2mi'],
  'Input:http': ['id', 'url', 'stable', 'priority', 'pnr', 'timeout_s', 'descramble', 't2mi'],
  'Input:hls': ['id', 'url', 'variant', 'stable', 'priority', 'pnr', 'descramble'],
  'Input:srt': ['id', 'mode', 'host', 'port', 'passphrase', 'streamid', 'latency_ms', 'priority', 'pnr', 'descramble', 't2mi'],
  'Input:rist': ['id', 'mode', 'host', 'port', 'profile', 'secret', 'username', 'password', 'users', 'buffer_ms', 'publish', 'priority', 'pnr', 'descramble'],
  // Stable mode of a network input: the delay first; the limits and the redundant inputs under
  // "More options" (the mirrors of an input are there too).
  StableMode: ['delay_s'],
  'Input:rtsp': ['id', 'url', 'transport', 'tracks', 'username', 'password', 'priority', 'timeout_s', 'descramble'],
  'Input:rtmp': ['id', 'mode', 'url', 'name', 'key', 'publish', 'priority', 'timeout_s'],
  'Input:file': ['id', 'path', 'loop', 'pace', 'priority', 'pnr', 'descramble', 't2mi'],
  'Input:dvb': ['id', 'adapter', 'pnr', 'priority', 'timeout_s', 'descramble'],
  // A webcam or capture card on this server (docs/capture.md): the devices and the format first,
  // the encode (profile, hardware, video, audio) under "More options".
  'Input:capture': ['id', 'video_device', 'audio_device', 'format', 'width', 'height', 'fps', 'priority', 'timeout_s', 'profile'],
  // A still picture as a slate, usually the fallback (the last input).
  'Input:image': ['id', 'path', 'url', 'priority', 'audio', 'audio_codec'],
  // A rendition of a transcoder (docs/transcoding.md).
  'Input:transcode': ['id', 'transcoder', 'rendition', 'priority'],
  // A stream of an external gammity over the link: the upstreams that provide it first.
  'Input:gammity': ['id', 'from', 'stream', 'priority', 'pnr', 'timeout_s', 'transport', 'mirror'],
  // Another stream of this server as input: which stream first.
  'Input:stream': ['id', 'stream', 'priority', 'pnr', 'timeout_s'],
  // What an adapter tunes to: the settings an operator knows from the transponder list first.
  'Tune:dvbs': ['frequency_mhz', 'polarization', 'symbol_rate', 'fec'],
  'Tune:dvbs2': ['frequency_mhz', 'polarization', 'symbol_rate', 'modulation', 'fec', 'stream_id'],
  'Tune:dvbt': ['frequency_mhz', 'bandwidth_mhz', 'modulation', 'fec'],
  'Tune:dvbt2': ['frequency_mhz', 'bandwidth_mhz', 'plp_id', 'modulation', 'fec'],
  'Tune:dvbc': ['frequency_mhz', 'symbol_rate', 'modulation', 'annex', 'fec'],
  'Output:udp': ['id', 'address', 'port', 'interface', 'ttl', 'rtp', 'cbr_kbps', 'subtitles'],
  'Output:http_ts': ['id', 'path', 'max_clients', 'subtitles'],
  'Output:hls': ['id', 'path', 'segment_s', 'window', 'container', 'low_latency', 'variants', 'subtitles', 'encryption', 'drm', 'push'],
  HlsEncryption: ['method', 'rotate_s'],
  HlsLowLatency: ['part_ms'],
  'Output:dash': ['id', 'path', 'segment_s', 'window', 'variants', 'subtitles', 'drm', 'push'],
  'Output:icecast': ['id', 'path', 'name', 'genre', 'language', 'max_clients'],
  // HTTP push of an HLS or DASH output, and the TS push output.
  HttpPush: ['url', 'method', 'auth', 'headers', 'delete_old', 'timeout_s', 'retries', 'queue'],
  'Output:http_push': ['id', 'url', 'method', 'auth', 'headers', 'timeout_s', 'reconnect_s'],
  'PushAuth:basic': ['username', 'password'],
  'PushAuth:bearer': ['token'],
  'PushAuth:sigv4': ['region', 'service', 'access_key', 'secret_key', 'session_token'],
  // `shared` is drawn by the port field of a listener (the shared SRT port or a port of its own).
  'Output:srt': ['id', 'mode', 'host', 'port', 'shared', 'passphrase', 'streamid', 'latency_ms', 'max_clients', 'subtitles'],
  'Output:rist': ['id', 'mode', 'host', 'port', 'profile', 'secret', 'username', 'password', 'users', 'buffer_ms'],
  'Output:rtmp': ['id', 'mode', 'url', 'key', 'reconnect_s', 'name', 'max_clients', 'play', 'ad_markers'],
  'Output:rtsp': ['id', 'name', 'max_clients', 'play'],
  'Output:webrtc': ['id', 'max_clients', 'play'],
  'Output:preview': ['id', 'source', 'mode', 'path', 'interval_s', 'width'],
  'Output:link': ['id', 'share', 'peers', 'transports', 'srt_latency_ms'],
  'Output:modulator': ['id', 'device', 'standard', 'frequency_mhz', 'modulation', 'symbol_rate_kbd', 'bandwidth_mhz', 'attenuation_db', 'gain', 'input_bitrate_kbps'],
  // Descrambling of an input: the key or the softcams first; secrets are write-only fields.
  'Descramble:biss': ['key', 'checksum', 'on_missing_key'],
  'Descramble:biss_e': ['esw', 'id', 'on_missing_key'],
  // The softcams (a primary and backups) and how they share the work first; the failover tunables, CAID and PID under "More options".
  'Descramble:cam': ['cams', 'mode', 'caid', 'ecm_pid', 'shift_ms', 'on_missing_key'],
  Processing: ['set_pnr', 'set_tsid', 'set_onid', 'service', 'pid_layout', 'pid_map', 'drop_pids', 'keep_pids', 'languages', 'psi'],
  // The transcoding of a stream: what a switch-on pins (the tab draws the renditions itself).
  StreamTranscode: ['hw', 'device', 'deinterlace', 'gop_s', 'on_full'],
  StreamEpg: ['source', 'channel', 'xmltv_id'],
  // settings.transcoding: the process limit, nice and the GPUs first; the cold-start tuning
  // (start_grace_s, max_concurrent_starts, docs/transcoding.md) under "More options".
  TranscodingSettings: ['max_processes', 'nice', 'gpus'],
  PlayPolicy: ['require', 'allow', 'backend'],
  Psi: ['mode', 'cat', 'nit', 'eit', 'tdt'],
  MuxNit: ['mode', 'scope', 'lcn', 'descriptors'],
  MuxPids: ['mode', 'start', 'block'],
  Backup: ['mode', 'on_all_failed', 'fail_on', 'down_after_s', 'return_after_s'],
  StreamQuality: ['enabled', 'video', 'audio', 'keyframe_interval_s', 'audio_languages', 'black', 'freeze', 'silence', 'loudness'],
  QualityDefaults: ['enabled', 'video', 'audio', 'keyframe_interval_s', 'black', 'freeze', 'silence', 'loudness'],
  // Settings pages: what each entry of a list shows first.
  // The balancer: how it weighs nodes first; asking a hook where to send a viewer is under "More options".
  BalancerSettings: ['max_load', 'zones'],
  Listener: ['bind', 'roles', 'tls'],
  RtmpListener: ['bind', 'tls'],
  RtspListener: ['bind', 'tls'],
  EpgSource: ['id', 'type', 'url', 'path', 'refresh_s', 'timeout_s', 'stream', 'adapter', 'input', 'days', 'timezone'],
  EpgExport: ['id', 'sources', 'file', 'http', 'gzip', 'days'],
  'AuthBackend:http': ['id', 'url', 'method', 'format', 'headers', 'timeout_ms', 'on_error'],
  'AuthBackend:static': ['id', 'users', 'tokens'],
  // Hooks: the address and the signing secret; the secret is made when the endpoint is added. The name,
  // timing, caching, error handling and the script live under "More options".
  'HookEndpoint:input_resolve': ['url', 'secret'],
  'HookEndpoint:config_validate': ['url', 'secret'],
  'HookEndpoint:epg_fetch': ['url', 'secret'],
  'HookEndpoint:output_resolve': ['url', 'secret'],
  'HookEndpoint:session_events': ['url', 'secret'],
  'HookEndpoint:input_select': ['url', 'secret'],
  'HookEndpoint:play_redirect': ['url', 'secret'],
  'HookEndpoint:stream_metadata': ['url', 'secret'],
  'HookEndpoint:scte35_decide': ['url', 'secret'],
  'HookEndpoint:alert_enrich': ['url', 'secret'],
  'HookEndpoint:record_done': ['url', 'secret'],
  'HookEndpoint:config_changed': ['url', 'secret'],
  'Exporter:influxdb': ['id', 'url', 'api', 'org', 'bucket', 'database', 'token', 'username', 'password', 'interval_s'],
  'Exporter:webhook': ['id', 'url', 'events', 'headers', 'template', 'content_type', 'cooldown_s', 'timeout_s'],
  'Exporter:slack': ['id', 'url', 'events', 'style', 'template', 'cooldown_s'],
  'Exporter:teams': ['id', 'url', 'events', 'cooldown_s'],
  'Exporter:telegram': ['id', 'bot_token', 'chat_id', 'events', 'template', 'cooldown_s'],
  'Exporter:email': ['id', 'host', 'port', 'tls', 'username', 'password', 'from', 'to', 'subject', 'events', 'cooldown_s'],
  'Exporter:pagerduty': ['id', 'routing_key', 'events', 'min_severity'],
  'Exporter:opsgenie': ['id', 'api_key', 'region', 'team', 'events', 'min_severity'],
  'Exporter:zabbix': ['id', 'address', 'host', 'interval_s'],
  // DRM key providers (docs/drm.md): what to give first; timeouts, retries, the stale limit, basic
  // authentication, extra headers and the Widevine policy sit under "More options".
  'DrmProvider:static': ['id', 'keys', 'pssh'],
  'DrmProvider:cpix': ['id', 'preset', 'url', 'token', 'content_id', 'tls'],
  'DrmProvider:widevine': ['id', 'url', 'signer', 'signing_key', 'signing_iv', 'content_id'],
  'DrmProvider:playready': ['id', 'key_seed', 'la_url', 'content_id'],
  // A softcam: what you type to connect first (its id follows the name); the id, the protocol, the CAID and the switch under "More options".
  Softcam: ['name', 'host', 'port', 'user', 'password', 'des_key'],
  Cas: ['id', 'name', 'super_cas_id', 'ecmg', 'emmg', 'fail', 'enabled'],
  UiServer: ['name', 'url', 'token'],
  KnownClient: ['name', 'match', 'user_agents', 'combine', 'description'],
  KnownPlayer: ['name', 'addresses', 'user_agent', 'combine'],
  ApiToken: ['name', 'role', 'token_hash'],
  Logging: ['level', 'format', 'stdout', 'file', 'syslog', 'ring_size'],
  Auth: ['play', 'publish', 'backends', 'login_rate_limit', 'session_ttl_s'],
  // The video and audio of a transcoder rendition (the Transcoders page draws the codec and frame rate itself).
  VideoEncode: ['codec', 'width', 'height', 'resize', 'rc', 'bitrate_kbps', 'max_bitrate_kbps', 'crf', 'profile', 'preset'],
  AudioProfile: ['codec', 'bitrate_kbps', 'sample_rate', 'channels', 'layout', 'volume_db'],
  Burn: ['type', 'name', 'text', 'format', 'timezone', 'track', 'position', 'size', 'color'],
  AdapterCi: ['enabled', 'device', 'ts_node', 'ca_delay_s', 'max_services'],
};

/** The order of the "More options" of a type, for the ones that read better than the schema order. */
export const MORE_ORDER: Record<string, string[]> = Object.fromEntries(
  ['input_resolve', 'config_validate', 'epg_fetch'].map((t) => [
    `HookEndpoint:${t}`,
    ['id', 'timeout_ms', 'on_error', 'cache_s', 'max_stale_s', 'max_concurrency', 'allowed_hosts', 'headers', 'exec'],
  ]),
);
// Session events: what to send and for which streams first, then the queue tuning.
MORE_ORDER['HookEndpoint:output_resolve'] = ['id', 'allowed_hosts', 'timeout_ms', 'on_error', 'cache_s', 'max_stale_s', 'max_concurrency', 'headers', 'exec'];
// Round 3: what steers the answer first (who may be sent to, what is reused, what is delivered), then timing and the script.
MORE_ORDER['HookEndpoint:input_select'] = ['id', 'timeout_ms', 'max_concurrency', 'headers', 'exec'];
MORE_ORDER['HookEndpoint:play_redirect'] = ['id', 'allowed_hosts', 'cache_s', 'cache_key', 'timeout_ms', 'max_concurrency', 'headers', 'exec'];
MORE_ORDER['HookEndpoint:stream_metadata'] = ['id', 'timeout_ms', 'max_concurrency', 'headers', 'exec'];
MORE_ORDER['HookEndpoint:scte35_decide'] = ['id', 'timeout_ms', 'max_concurrency', 'headers', 'exec'];
MORE_ORDER['HookEndpoint:alert_enrich'] = ['id', 'cache_s', 'timeout_ms', 'max_concurrency', 'headers', 'exec'];
MORE_ORDER['HookEndpoint:record_done'] = ['id', 'units', 'streams', 'timeout_ms', 'batch_max', 'batch_ms', 'max_age_s', 'spool_mb', 'headers', 'exec'];
MORE_ORDER['HookEndpoint:config_changed'] = ['id', 'include', 'origins', 'timeout_ms', 'batch_max', 'batch_ms', 'max_age_s', 'spool_mb', 'headers', 'exec'];
MORE_ORDER['HookEndpoint:session_events'] = ['id', 'events', 'update_s', 'streams', 'timeout_ms', 'batch_max', 'batch_ms', 'max_age_s', 'spool_mb', 'headers', 'exec'];

/**
 * Whether a known client (`match` and `user_agents`) or known player (`addresses` and `user_agent`)
 * lists both addresses and user agents: only then does "Any of these / All of these" mean something.
 */
export function bothListed(value: unknown, layout: string): boolean {
  const row = (value ?? {}) as Record<string, unknown>;
  const filled = (k: string) => Array.isArray(row[k]) && (row[k] as unknown[]).length > 0;
  return layout === 'KnownClient' ? filled('match') && filled('user_agents') : filled('addresses') && filled('user_agent');
}

/** Types offered when adding an input or output (the reserved ones stay out of the menu). */
export const OFFERED: Record<string, string[]> = {
  // A DRM service is what most providers are: its key server first.
  DrmProvider: ['cpix', 'static', 'widevine', 'playready'],
  // The hook for a provisioning source is made on the Provisioning page, together with the source.
  HookEndpoint: [
    'input_resolve',
    'output_resolve',
    'session_events',
    'config_validate',
    'epg_fetch',
    'input_select',
    'scte35_decide',
    'play_redirect',
    'stream_metadata',
    'alert_enrich',
    'record_done',
    'config_changed',
  ],
  Input: ['udp', 'http', 'hls', 'srt', 'rist', 'rtsp', 'rtmp', 'file', 'pcap', 'dvb', 'capture', 'gammity', 'stream', 'transcode'],
  Output: ['udp', 'http_ts', 'hls', 'dash', 'webrtc', 'icecast', 'srt', 'rist', 'rtmp', 'rtsp', 'http_push', 'preview', 'link', 'modulator'],
};

export const TYPE_LABEL: Record<string, string> = {
  udp: 'UDP or RTP',
  http: 'HTTP',
  hls: 'HLS',
  srt: 'SRT',
  rist: 'RIST',
  rtsp: 'RTSP',
  rtmp: 'RTMP',
  file: 'File',
  image: 'Picture (slate)',
  dvb: 'DVB adapter',
  capture: 'Capture device (webcam, capture card)',
  gammity: 'External gammity (link)',
  transcode: 'Transcoder rendition',
  dvbs: 'DVB-S (satellite)',
  dvbs2: 'DVB-S2 (satellite)',
  dvbt: 'DVB-T (terrestrial)',
  dvbt2: 'DVB-T2 (terrestrial)',
  dvbc: 'DVB-C (cable)',
  stream: 'Another stream (this server)',
  http_ts: 'HTTP-TS',
  dash: 'DASH',
  webrtc: 'WebRTC (WHEP)',
  http_push: 'HTTP push (TS)',
  icecast: 'Internet radio (Icecast)',
  preview: 'Preview',
  link: 'Gammity link (to peers)',
  modulator: 'DVB modulator (experimental)',
  biss: 'BISS mode 1',
  biss_e: 'BISS mode E (not verified against hardware)',
  none: 'None (no descrambling, whatever is set above)',
  cam: 'Softcam (newcamd)',
  ci: 'CI module (DVB-CI)',
  static: 'Static list of users and tokens',
  influxdb: 'InfluxDB',
  webhook: 'Webhook',
  slack: 'Slack (or Mattermost, Discord)',
  teams: 'Microsoft Teams',
  pagerduty: 'PagerDuty',
  opsgenie: 'Opsgenie',
  telegram: 'Telegram',
  email: 'E-mail (SMTP)',
  zabbix: 'Zabbix',
  input_resolve: 'Get the address of an input',
  config_validate: 'Check a change before it is saved',
  epg_fetch: 'Fetch a programme guide',
  output_resolve: 'Address or key of a push output',
  session_events: 'Session events (billing, audience)',
  input_select: 'Which input to prefer',
  scte35_decide: 'What to do with an ad break',
  play_redirect: 'Where to send a viewer',
  stream_metadata: 'Names and logos of streams',
  alert_enrich: 'More detail for an alert',
  record_done: 'A recording is sealed',
  config_changed: 'Every config change',
};

/** Labels of a type tag that differ per kind of entry (`static` is also an access backend). */
const REF_LABEL: Record<string, Record<string, string>> = {
  DrmProvider: {
    static: 'Static keys (fixed content keys)',
    cpix: 'Key server (CPIX or SPEKE)',
    widevine: 'Widevine key API (signed requests)',
    playready: 'PlayReady key seed (keys derived locally)',
  },
};

/** The label of a type tag of the entries of kind `ref` (a `$defs` name); undefined when it has none. */
export function typeLabel(ref: string | undefined, tag: string | undefined): string | undefined {
  if (tag === undefined) return undefined;
  return (ref ? REF_LABEL[ref]?.[tag] : undefined) ?? TYPE_LABEL[tag];
}

export const SINGULAR: Record<string, string> = {
  providers: 'key provider',
  inputs: 'input',
  outputs: 'output',
  backends: 'backend',
  listeners: 'listener',
  cas: 'CA system',
  softcam: 'softcam',
  api_tokens: 'API token',
  servers: 'server',
  sources: 'source',
  exports: 'export',
  exporters: 'exporter',
  endpoints: 'hook',
};

/** Settings that carry over when the type of an input or output changes. */
const CARRY = [
  'id',
  'enabled',
  'pnr',
  'priority',
  'timeout_s',
  'path',
  'host',
  'port',
  'mode',
  'passphrase',
  'streamid',
  'latency_ms',
  'play',
  'max_clients',
  'address',
  'interface',
  'rtp',
  'url',
];

/** What a new hook endpoint of each type is called until its owner renames it: `resolve`, `validate`, `guide`. */
const HOOK_ID: Record<string, string> = {
  input_resolve: 'resolve',
  config_validate: 'validate',
  epg_fetch: 'guide',
  output_resolve: 'destination',
  session_events: 'sessions',
  input_select: 'select',
  scte35_decide: 'ad-breaks',
  play_redirect: 'redirect',
  stream_metadata: 'metadata',
  alert_enrich: 'enrich',
  record_done: 'recordings',
  config_changed: 'changes',
};

/** A new input or output of `tag` with an id not used in `taken`; carries over what fits from `previous`. */
export function newItem(
  model: SchemaModel,
  unionNode: Node,
  tag: string,
  taken: string[],
  previous?: Record<string, unknown>,
): Record<string, unknown> {
  const variant = model.variant(unionNode, tag);
  const props = variant?.properties ?? {};
  const item: Record<string, unknown> = { type: tag };
  if (previous) {
    for (const key of CARRY) {
      if (key in props && previous[key] !== undefined && previous[key] !== null) item[key] = previous[key];
    }
  }
  // An id that only said what the old type was (`hls`, `hls-2`) says what the new one is; an id
  // somebody typed stays.
  if (typeof item.id === 'string' && typeof previous?.type === 'string' && (isTypeId(item.id, previous.type) || isTypeId(item.id, HOOK_ID[previous.type] ?? ''))) delete item.id;
  if (item.id === undefined) item.id = uniqueId(model.shape(unionNode).ref === 'HookEndpoint' ? (HOOK_ID[tag] ?? typeBase(tag)) : typeBase(tag), taken);
  // A new SRT output listens on the shared SRT port of the server (fewest clicks): callers pick
  // the stream with their stream id, no port to choose.
  if (tag === 'srt' && model.shape(unionNode).ref === 'Output' && item.mode === undefined && 'shared' in props) {
    item.mode = 'listener';
    item.shared = true;
  }
  // The entry starts with the defaults of the settings its form shows (task 18.7), so it is pinned.
  return prefillDefaults(model, variant, `${model.shape(unionNode).ref ?? ''}:${tag}`, PRIMARY, item);
}

/** Settings that carry over when the delivery system of a tuning changes. */
const TUNE_CARRY = ['frequency_mhz', 'symbol_rate', 'polarization', 'fec', 'bandwidth_mhz'];

/**
 * A union value of another variant. Types start empty (`{ type }`); a tuning keeps the
 * frequency, symbol rate and the like that the new delivery system also has.
 */
export function retag(
  model: SchemaModel,
  unionNode: Node,
  tagKey: string,
  tag: string,
  previous?: Record<string, unknown>,
): Record<string, unknown> {
  const out: Record<string, unknown> = { [tagKey]: tag };
  if (tagKey !== 'system' || !previous) return out;
  const props = model.variant(unionNode, tag)?.properties ?? {};
  for (const key of TUNE_CARRY) {
    if (key in props && previous[key] !== undefined && previous[key] !== null) out[key] = previous[key];
  }
  return out;
}

/**
 * The types of a tagged-union setting that validation refuses at that place, so the form does not
 * offer them (see `descramble` in crates/gammity-config/src/validate/cas.rs). `owner` is the path
 * of the object that holds the setting `key`, `value` that object.
 *
 * - `ci` descrambling needs a `dvb` input: on an input of another type it is refused. (On an
 *   adapter every type is accepted as the default of its `dvb` inputs: biss, biss_e, ci, cam.)
 */
export function refusedTypes(owner: string, key: string, value: unknown): string[] {
  const type = (value as { type?: unknown } | null | undefined)?.type;
  if (key === 'descramble' && /(^|\.)inputs\[\d+\]$/.test(owner) && type !== 'dvb') return ['ci'];
  return [];
}

/** The next free number of a stream's inputs or outputs: they are numbered 1, 2, 3, ... and the operator never types an id. */
export function nextItemId(taken: string[]): string {
  let n = 1;
  while (taken.includes(String(n))) n += 1;
  return String(n);
}

/** Outputs are numbered the same way as inputs. */
export const nextOutputId = nextItemId;
