// Help texts come from the doc comments of the config types (the schema), and those name other
// settings by their path in the file: `streams[].epg.source`, `settings.failover`. People who
// use the dashboard never see that file, so a path in a help text is turned into words
// ("epg source", "failover") before it is shown (copy rule 2.11). No imports: unit tests load it.

/** First segments of the paths that name a setting of the config. */
const ROOTS = [
  'ui',
  'epg',
  'settings',
  'auth',
  'http',
  'rtmp',
  'link',
  'cluster',
  'monitoring',
  'logging',
  'users',
  'streams',
  'adapters',
  'softcam',
  'cas',
  'multiplexes',
  'transcoders',
  'api_tokens',
  'nodes',
  'scramble',
  'descramble',
  'transcode_profiles',
  'inputs',
  'outputs',
  'processing',
  'dvr',
  'backup',
  'failover',
  'quality',
  'transcoding',
].join('|');

/** `settings.failover`, `streams[].epg.source`, `nodes[].id`, `link.upstreams[]`. */
const PATH = new RegExp(`\\b(?:(?:${ROOTS})(?:\\[\\])?(?:\\.[a-z_0-9]+(?:\\[\\])?)+|[a-z_]+\\[\\](?:\\.[a-z_]+(?:\\[\\])?)*)`, 'g');

/** The last segments that say little alone: they are read together with the one before. */
const WEAK = new Set(['id', 'name', 'source', 'channel', 'url', 'path', 'bind', 'host']);

/** `streams[].epg.source` becomes "epg source"; `settings.failover` becomes "failover". */
export function wordsOfPath(path: string): string {
  const segments = path.replace(/\[\]/g, '').split('.').filter(Boolean);
  if (segments.length === 0) return path;
  const last = segments[segments.length - 1];
  const take = WEAK.has(last) && segments.length >= 2 ? segments.slice(-2) : [last];
  return take.join(' ').replace(/_/g, ' ');
}

/** The text with every config path in it written as words. */
export function plain(text: string): string {
  return text.replace(PATH, (m) => wordsOfPath(m));
}
