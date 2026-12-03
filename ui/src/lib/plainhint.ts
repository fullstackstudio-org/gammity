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

/** `docs/cas.md` and `docs/track-selection.md`: a reference to a page of the documentation. */
const DOC = /\b(?:docs\/)([a-z0-9-]+)\.md\b/g;

/** "the CAS documentation", "the track selection documentation". */
function docWords(name: string): string {
  const words = name.replace(/-/g, ' ');
  return `the ${name.length <= 4 ? words.toUpperCase() : words} documentation`;
}

/** The text with every config path in it written as words, and doc file names as page names. */
export function plain(text: string): string {
  return text.replace(DOC, (_, name: string) => docWords(name)).replace(PATH, (m) => wordsOfPath(m));
}
