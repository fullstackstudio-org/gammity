// The addresses a stream exposes, built from its configured outputs and the HTTP listeners that
// carry the `play` role. Nothing here asks the server: it is the same arithmetic the server does
// (default paths with `{id}`, `/index.m3u8` for HLS, `/manifest.mpd` for DASH). An access policy
// that wants a token is not reflected: the URLs are shown without one.

import type { CfgStream } from './streamcfg';
import { partIdOf, renditionIds } from './transcode/inline.ts';
import { onSharedPort, sharedCallerUrl, sharedSrtPort, srtRouteName } from './srtshared.ts';

export type PlayGroup = 'web' | 'srt' | 'rist' | 'rtmp' | 'rtsp' | 'push';

export interface PlayUrl {
  group: PlayGroup;
  /** Protocol badge: `Player` (the embeddable page), `Realtime` (that page over WebRTC), `WHEP`, `HLS`, `DASH`, `HTTP-TS`, `Radio`, `JPEG`, `SRT`, `RIST`, `RTMP`, `RTMPS`, `RTSP`, `RTSPS`, `UDP`, `RTP`. */
  protocol: string;
  /** The output (`id` of the stream's `outputs[]`) the address belongs to. */
  output: string;
  url: string;
  enabled: boolean;
}

interface Listener {
  bind?: string;
  roles?: string[];
  tls?: unknown;
}

/** The port of a `host:port` or `[v6]:port` bind address. */
function portOf(bind: string): number | null {
  const m = bind.match(/:(\d+)$/);
  return m ? Number(m[1]) : null;
}

/**
 * Scheme, host and port viewers use for the `play` role: the listener the dashboard is served
 * from when it plays, else the first listener that plays. The host is the one in the address bar.
 */
export function playBase(config: unknown, here: { protocol: string; hostname: string; port: string }): string {
  const listeners = ((config as { http?: { listeners?: Listener[] } } | null)?.http?.listeners ?? []).filter(
    (l) => !l.roles || l.roles.includes('play'),
  );
  const current = Number(here.port || (here.protocol === 'https:' ? 443 : 80));
  const listener = listeners.find((l) => l.bind && portOf(l.bind) === current) ?? listeners[0];
  const host = here.hostname.includes(':') ? `[${here.hostname}]` : here.hostname;
  if (!listener?.bind) return `${here.protocol}//${host}${here.port ? `:${here.port}` : ''}`;
  const scheme = listener.tls ? 'https' : 'http';
  const port = portOf(listener.bind);
  const standard = (scheme === 'https' && port === 443) || (scheme === 'http' && port === 80);
  return `${scheme}://${host}${port && !standard ? `:${port}` : ''}`;
}

const DEFAULT_PATH: Record<string, string> = {
  http_ts: '/play/{id}',
  hls: '/hls/{id}',
  dash: '/dash/{id}',
  icecast: '/radio/{id}',
  preview: '/preview/{id}.jpg',
  webrtc: '/webrtc/{id}',
};

/**
 * Every address of the stream, in the order of its outputs. On a stream that is transcoded, an
 * output bound to a part other than the first rendition is served under the address of that part
 * (`/play/tv~sd`) unless it has a path of its own; the first rendition keeps the stream's address.
 */
export function playUrls(stream: CfgStream, config: unknown, here: { protocol: string; hostname: string; port: string }): PlayUrl[] {
  const base = playBase(config, here);
  const out: PlayUrl[] = [];
  const transcode = stream.transcode as Record<string, unknown> | null | undefined;
  const profiles = ((config as { transcode_profiles?: Record<string, unknown>[] } | null)?.transcode_profiles ?? []) as Record<string, unknown>[];
  const ids = transcode && transcode.enabled !== false ? renditionIds(transcode, profiles) : [];
  for (const o of stream.outputs ?? []) {
    const enabled = o.enabled !== false;
    const part = ids.length > 0 && typeof o.rendition === 'string' ? partIdOf(stream.id, o.rendition, ids) : stream.id;
    const path = () => {
      const custom = typeof o.path === 'string' && o.path !== '' ? o.path : DEFAULT_PATH[o.type];
      return custom.replaceAll('{id}', part);
    };
    const num = (key: string) => (typeof o[key] === 'number' ? (o[key] as number) : undefined);
    const str = (key: string) => (typeof o[key] === 'string' && o[key] !== '' ? (o[key] as string) : undefined);
    switch (o.type) {
      case 'hls':
        out.push({ group: 'web', protocol: 'HLS', output: o.id, url: `${base}${path().replace(/\/$/, '')}/index.m3u8`, enabled });
        // The player page (task 16.10) plays the first HLS output of the stream.
        if (!out.some((u) => u.protocol === 'Player')) {
          out.push({ group: 'web', protocol: 'Player', output: o.id, url: `${base}/embed/${stream.id}`, enabled });
        }
        break;
      case 'dash':
        out.push({ group: 'web', protocol: 'DASH', output: o.id, url: `${base}${path().replace(/\/$/, '')}/manifest.mpd`, enabled });
        break;
      case 'http_ts':
        out.push({ group: 'web', protocol: 'HTTP-TS', output: o.id, url: `${base}${path()}`, enabled });
        break;
      case 'icecast':
        out.push({ group: 'web', protocol: 'Radio', output: o.id, url: `${base}${path()}`, enabled });
        break;
      case 'preview':
        out.push({ group: 'web', protocol: 'JPEG', output: o.id, url: `${base}${path()}`, enabled });
        break;
      case 'webrtc':
        // WHEP: a browser or OBS posts its SDP offer here; the player page plays it with mode=realtime.
        out.push({ group: 'web', protocol: 'WHEP', output: o.id, url: `${base}${path().replace(/\/$/, '')}/whep`, enabled });
        if (!out.some((u) => u.protocol === 'Realtime')) {
          out.push({ group: 'web', protocol: 'Realtime', output: o.id, url: `${base}/embed/${stream.id}?mode=realtime`, enabled });
        }
        break;
      case 'srt': {
        const port = num('port');
        const streamid = str('streamid');
        if (onSharedPort(o)) {
          // On the shared SRT port the caller names the stream in its stream id.
          out.push({ group: 'srt', protocol: 'SRT', output: o.id, url: sharedCallerUrl(here.hostname, sharedSrtPort(config), srtRouteName(part, o)), enabled });
        } else if (str('mode') === 'listener') {
          const host = here.hostname.includes(':') ? `[${here.hostname}]` : here.hostname;
          out.push({ group: 'srt', protocol: 'SRT', output: o.id, url: `srt://${host}:${port ?? ''}${streamid ? `?streamid=${streamid}` : ''}`, enabled });
        } else {
          out.push({ group: 'push', protocol: 'SRT', output: o.id, url: `srt://${str('host') ?? ''}:${port ?? ''}${streamid ? `?streamid=${streamid}` : ''}`, enabled });
        }
        break;
      }
      case 'rist': {
        // A listener is played from the server's address, a caller is a destination (like SRT).
        const port = num('port');
        if (str('mode') === 'listener') {
          const host = here.hostname.includes(':') ? `[${here.hostname}]` : here.hostname;
          out.push({ group: 'rist', protocol: 'RIST', output: o.id, url: `rist://${host}:${port ?? ''}`, enabled });
        } else {
          out.push({ group: 'push', protocol: 'RIST', output: o.id, url: `rist://${str('host') ?? ''}:${port ?? ''}`, enabled });
        }
        break;
      }
      case 'rtmp': {
        // Only a listener output is played from here; a push output is a destination.
        if (str('mode') !== 'listener') break;
        const rtmp = (config as { rtmp?: { listeners?: Listener[]; app?: string } } | null)?.rtmp;
        const listener = rtmp?.listeners?.[0];
        if (!listener?.bind) break;
        const scheme = listener.tls ? 'rtmps' : 'rtmp';
        const port = portOf(listener.bind);
        const standard = (scheme === 'rtmp' && port === 1935) || (scheme === 'rtmps' && port === 443);
        const host = here.hostname.includes(':') ? `[${here.hostname}]` : here.hostname;
        out.push({
          group: 'rtmp',
          protocol: scheme === 'rtmps' ? 'RTMPS' : 'RTMP',
          output: o.id,
          url: `${scheme}://${host}${port && !standard ? `:${port}` : ''}/${rtmp?.app || 'live'}/${str('name') ?? part}`,
          enabled,
        });
        break;
      }
      case 'rtsp': {
        const rtsp = (config as { rtsp?: { listeners?: Listener[] } } | null)?.rtsp;
        const listener = rtsp?.listeners?.[0];
        if (!listener?.bind) break;
        const scheme = listener.tls ? 'rtsps' : 'rtsp';
        const port = portOf(listener.bind);
        const standard = (scheme === 'rtsp' && port === 554) || (scheme === 'rtsps' && port === 322);
        const host = here.hostname.includes(':') ? `[${here.hostname}]` : here.hostname;
        out.push({
          group: 'rtsp',
          protocol: scheme === 'rtsps' ? 'RTSPS' : 'RTSP',
          output: o.id,
          url: `${scheme}://${host}${port && !standard ? `:${port}` : ''}/${str('name') ?? stream.id}`,
          enabled,
        });
        break;
      }
      case 'udp':
        out.push({
          group: 'push',
          protocol: o.rtp === true ? 'RTP' : 'UDP',
          output: o.id,
          url: `${o.rtp === true ? 'rtp' : 'udp'}://${str('address') ?? ''}:${num('port') ?? ''}`,
          enabled,
        });
        break;
      default:
        break;
    }
  }
  return out;
}
