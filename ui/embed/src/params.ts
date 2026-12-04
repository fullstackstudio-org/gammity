// What the player page reads from its own address and config, as plain functions (no DOM), so
// they can be tested with `npm run test:unit`.

/** What the server tells the page about the stream (`data-config`). */
export interface Config {
  stream: string;
  /** Playlist of the HLS output of the stream, without a query. */
  hls: string | null;
  /** The HLS output offers low-latency HLS. */
  low_latency: boolean;
  /** Directory of the archive routes (`/dvr/{stream}`), when the stream records. */
  dvr: string | null;
  /** WHEP endpoint for realtime viewing, when the stream has one. */
  whep: string | null;
}

/** The address parameters that go on to every media request. */
const FORWARDED = ['token', 'tracks', 'alang'] as const;

/** Parses `data-config`; anything else than an object with a stream id is refused. */
export function parseConfig(raw: string | undefined): Config | null {
  if (!raw) return null;
  try {
    const v = JSON.parse(raw) as Partial<Config>;
    if (typeof v.stream !== 'string' || !v.stream) return null;
    return {
      stream: v.stream,
      hls: typeof v.hls === 'string' ? v.hls : null,
      low_latency: v.low_latency === true,
      dvr: typeof v.dvr === 'string' ? v.dvr : null,
      whep: typeof v.whep === 'string' ? v.whep : null,
    };
  } catch {
    return null;
  }
}

/** `?token=..&tracks=..&alang=..` of the page, for the media addresses (`''` when none). */
export function forwarded(search: string): string {
  const from = new URLSearchParams(search);
  const to = new URLSearchParams();
  for (const key of FORWARDED) {
    const value = from.get(key);
    if (value) to.set(key, value);
  }
  const text = to.toString();
  return text ? `?${text}` : '';
}

/**
 * The start of a catch-up view as Unix seconds: `from=1764590000`, `from=-300` (five minutes
 * ago) or `from=2026-12-01T10:00:00Z`. `null` when there is none or it makes no sense.
 */
export function parseFrom(value: string | null, nowMs: number): number | null {
  if (!value) return null;
  const now = Math.floor(nowMs / 1000);
  let unix: number;
  if (/^\d{9,11}$/.test(value)) unix = Number(value);
  else if (/^-\d{1,7}$/.test(value)) unix = now + Number(value);
  else {
    // Only ISO times: Date.parse alone also takes '12' as a date.
    if (!/^\d{4}-\d{2}-\d{2}/.test(value)) return null;
    const ms = Date.parse(value);
    if (Number.isNaN(ms)) return null;
    unix = Math.floor(ms / 1000);
  }
  // The archive routes take 2000-01-01 up to 2100-01-01, and nothing from the future.
  if (unix < 946_684_800 || unix > now) return null;
  return unix;
}

/** The address of the playlist to play. */
export function playlistUrl(config: Config, search: string, nowMs: number): { url: string; dvr: boolean } | { error: string } {
  const query = forwarded(search);
  const from = new URLSearchParams(search).get('from');
  if (from) {
    const unix = parseFrom(from, nowMs);
    if (unix === null) return { error: 'The from value is not a time in the past. Use Unix seconds, -seconds or an ISO time.' };
    if (!config.dvr) return { error: 'This stream has no archive to play from.' };
    return { url: `${config.dvr}/index-${unix}-now.m3u8${query}`, dvr: true };
  }
  if (!config.hls) return { error: 'This stream has no live output a browser can play.' };
  return { url: `${config.hls}${query}`, dvr: false };
}

/** `m:ss` or `h:mm:ss`. */
export function clock(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

/** What to tell the viewer about a failed request, by HTTP status. */
export function refusal(code: number | undefined): string {
  switch (code) {
    case 401:
    case 403:
      return 'This stream needs a valid token. Check the address you were given.';
    case 404:
      return 'This stream, or this part of its archive, is not available.';
    case 400:
      return 'The server did not accept the request. Check the tracks and from values in the address.';
    case 422:
      return 'This browser cannot play the video of this stream in realtime. Try Safari for H.265, or Chrome, Edge or Firefox for AV1.';
    case 429:
      return 'Too many viewers right now. Try again in a moment.';
    case 503:
      return 'The stream is starting. Trying again.';
    default:
      return 'The stream could not be played.';
  }
}

/**
 * The ICE servers of the `Link` headers a WHEP endpoint sends (RFC 9725 section 4.6):
 * `<turn:host?transport=udp>; rel="ice-server"; username="u"; credential="p"`. Several headers
 * reach the page joined by commas. Links of other relations are left out.
 */
export function iceServers(header: string | null): RTCIceServer[] {
  const out: RTCIceServer[] = [];
  if (!header) return out;
  const link = /<([^>]*)>((?:\s*;\s*[A-Za-z-]+\s*=\s*(?:"(?:[^"\\]|\\.)*"|[^;,\s]*))*)/g;
  const param = /;\s*([A-Za-z-]+)\s*=\s*(?:"((?:[^"\\]|\\.)*)"|([^;,\s]*))/g;
  for (const m of header.matchAll(link)) {
    const url = m[1].trim();
    if (!/^(stun|stuns|turn|turns):/.test(url)) continue;
    const params: Record<string, string> = {};
    for (const p of m[2].matchAll(param)) {
      params[p[1].toLowerCase()] = p[2] !== undefined ? p[2].replace(/\\(.)/g, '$1') : p[3];
    }
    if (params.rel !== 'ice-server') continue;
    const server: RTCIceServer = { urls: url };
    if (params.username !== undefined) server.username = params.username;
    if (params.credential !== undefined) server.credential = params.credential;
    out.push(server);
  }
  return out;
}
