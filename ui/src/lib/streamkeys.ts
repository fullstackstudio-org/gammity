// The key fields of each kind of input and output: what the drawer of an item and the wizard show
// directly. Every other setting of the type sits in the one Advanced section of the drawer, so
// nothing the schema has is unreachable (the drawer draws "all properties minus these").

import type { InputInfo, MediaFile, OutputInfo } from './api-types';
import type { MarkState } from './components/StatusMark.svelte';
import { FAIL_CLOSED, failedClosed } from './drm';
import { libraryName } from './media.ts';
import type { Node, SchemaModel } from './schema';

/** Fields of an input shown at once, by type. `id` is always first and `descramble` has its own block. */
export const INPUT_KEYS: Record<string, string[]> = {
  udp: ['address', 'port', 'interface'],
  srt: ['mode', 'host', 'port', 'latency_ms', 'passphrase'],
  rist: ['mode', 'host', 'port', 'profile', 'secret', 'buffer_ms'],
  http: ['url'],
  hls: ['url', 'variant'],
  rtsp: ['url', 'transport'],
  rtmp: ['mode', 'url', 'name', 'key'],
  file: ['path', 'loop'],
  pcap: ['path', 'flow', 'loop'],
  image: ['path'],
  dvb: ['adapter', 'pnr'],
  capture: ['video_device', 'audio_device', 'format', 'width', 'height', 'fps'],
  gammity: ['from', 'stream', 'transport'],
  stream: ['stream'],
  transcode: ['transcoder', 'rendition'],
};

/** Fields of an output shown at once, by type. */
export const OUTPUT_KEYS: Record<string, string[]> = {
  udp: ['address', 'port', 'interface'],
  http_ts: ['path'],
  hls: ['path', 'segment_s', 'window', 'container', 'drm'],
  dash: ['path', 'segment_s', 'window', 'drm'],
  srt: ['mode', 'host', 'port', 'latency_ms', 'passphrase'],
  rist: ['mode', 'host', 'port', 'profile', 'secret', 'buffer_ms'],
  rtmp: ['mode', 'url', 'key'],
  icecast: ['path', 'name'],
  http_push: ['url', 'method'],
  preview: ['mode', 'path'],
  link: ['share', 'peers'],
  modulator: ['device', 'standard', 'frequency_mhz'],
};

export type ItemKind = 'inputs' | 'outputs';

/** What an item of a stream's list is, in words, for the row and the drawer title. */
export const TYPE_WORD: Record<string, string> = {
  udp: 'UDP',
  http: 'HTTP',
  hls: 'HLS',
  srt: 'SRT',
  rist: 'RIST',
  rtsp: 'RTSP',
  rtmp: 'RTMP',
  file: 'File',
  pcap: 'Capture file',
  image: 'Picture',
  dvb: 'DVB',
  capture: 'Capture',
  gammity: 'Gammity link',
  stream: 'Stream',
  transcode: 'Transcoder',
  http_ts: 'HTTP-TS',
  dash: 'DASH',
  icecast: 'Radio',
  http_push: 'HTTP push',
  preview: 'Preview',
  link: 'Link',
  modulator: 'Modulator',
};

export const typeWord = (type: string | undefined): string => TYPE_WORD[type ?? ''] ?? (type ?? '').toUpperCase();

/** The properties of one variant of a union (an input or output type), for the drawer. */
export function variantProps(model: SchemaModel, itemNode: Node, type: string): { props: Record<string, Node>; required: string[] } {
  const variant = model.variant(itemNode, type);
  return { props: variant?.properties ?? {}, required: variant?.required ?? [] };
}

/**
 * Splits the settings of an item into the key ones, the descramble block and the rest (Advanced).
 * The key list keeps its order; a key the schema does not know for the type is skipped.
 */
export function splitKeys(
  kind: ItemKind,
  type: string,
  props: Record<string, Node>,
): { key: string[]; advanced: string[]; descramble: boolean } {
  // Priority (the failover order) and stable mode are part of how every input is used, not advanced.
  const always = kind === 'inputs' ? ['stable', 'priority'] : [];
  const wanted = [...((kind === 'inputs' ? INPUT_KEYS : OUTPUT_KEYS)[type] ?? []), ...always];
  const key = wanted.filter((k) => k in props);
  // The text overlay of a picture input is not offered in the dashboard (it stays valid in the config).
  const hidden = new Set(['type', 'id', 'enabled', 'descramble', ...key, ...(kind === 'inputs' && type === 'image' ? ['text'] : [])]);
  const advanced = Object.keys(props).filter((k) => !hidden.has(k));
  return { key, advanced, descramble: 'descramble' in props };
}

type Obj = Record<string, unknown>;

/** An input or output in a few words, without credentials: `udp://239.1.1.1:5000`, `adapter t1, program 103`. */
export function describeItem(item: Obj, library: MediaFile[] = []): string {
  const str = (k: string) => (typeof item[k] === 'string' && item[k] !== '' ? (item[k] as string) : undefined);
  const port = typeof item.port === 'number' ? `:${item.port}` : '';
  switch (item.type) {
    case 'udp': {
      const a = str('address');
      return a ? `${item.rtp === true ? 'rtp' : 'udp'}://${a}${port}` : 'address not set';
    }
    case 'srt':
    case 'rist':
      return `${str('mode') ?? 'caller'} ${str('host') ?? '0.0.0.0'}${port}`;
    case 'http':
    case 'hls':
    case 'rtsp':
    case 'rtmp':
    case 'http_push': {
      const url = str('url');
      if (!url) return str('name') ?? str('path') ?? 'not set';
      return url.replace(/\/\/[^/@]*@/, '//').replace(/\?.*$/, '');
    }
    case 'file': {
      // A library file shows its display name, not the internal path.
      const p = str('path');
      return p ? libraryName(library, p) : 'path not set';
    }
    case 'pcap': {
      const p = str('path');
      return p ? `${p.split('/').pop()}${str('flow') ? ` (${str('flow')})` : ''}` : 'path not set';
    }
    case 'dvb':
      return `adapter ${str('adapter') ?? '?'}${typeof item.pnr === 'number' ? `, program ${item.pnr}` : ''}`;
    case 'capture': {
      const device = str('video_device')?.replace(/^\/dev\/(v4l\/by-(id|path)\/)?/, '') ?? 'device not set';
      const size = typeof item.width === 'number' && typeof item.height === 'number' ? `, ${item.width}x${item.height}` : '';
      return `${device}${size}${typeof item.fps === 'number' ? ` at ${item.fps} fps` : ''}${str('audio_device') ? `, audio ${str('audio_device')}` : ''}`;
    }
    case 'gammity': {
      const from = Array.isArray(item.from) ? (item.from as unknown[]).map(String).join(', ') : str('from');
      return `${from || str('url') || '?'} / ${str('stream') ?? '?'}`;
    }
    case 'stream':
      // The row and the wizard look the name up (it is live state); this is the id.
      return str('stream') ?? 'stream not set';
    case 'transcode':
      return `${str('transcoder') ?? '?'} / ${str('rendition') ?? '?'}`;
    case 'http_ts':
    case 'dash':
    case 'icecast':
      return str('path') ?? 'default address';
    case 'image': {
      const p = str('path');
      return p ? libraryName(library, p) : (str('url') ?? 'picture not set');
    }
    default:
      return str('path') ?? str('url') ?? '';
  }
}

const reasonText: Record<string, string> = {
    no_data: 'no data',
    no_psi: 'no PAT/PMT',
    scrambled: 'scrambled',
    cc_errors: 'CC errors',
  };

export function inputState(i: InputInfo): { mark: MarkState; word: string; line: 'live' | 'standby' | 'failed' } {
    const why = i.health_reason ? `: ${reasonText[i.health_reason] ?? i.health_reason}` : '';
    if (!i.enabled) return { mark: 'off', word: 'Disabled', line: 'standby' };
    if (i.error) return { mark: 'error', word: 'Error', line: 'failed' };
    // A capture device that is missing or held by another program is waited for (AD-74).
    if (i.capture?.state === 'waiting_for_device') return { mark: 'error', word: 'Waiting for the device', line: 'failed' };
    if (i.active && i.signal) return { mark: 'onair', word: 'On air', line: 'live' };
    if (i.active) return { mark: 'error', word: `No signal${why}`, line: 'failed' };
    if (i.health === 'healthy') return { mark: 'idle', word: 'Standby, healthy', line: 'standby' };
    if (i.health === 'starting') return { mark: 'starting', word: 'Starting', line: 'standby' };
    if (i.health === 'unhealthy') return { mark: 'error', word: `Unavailable${why}`, line: 'failed' };
    return { mark: 'off', word: 'Standby, not running', line: 'standby' };
  }

export function outputState(o: OutputInfo): { mark: MarkState; word: string } {
    switch (o.state) {
      case 'running':
        return { mark: 'onair', word: 'Online' };
      case 'failed':
        return { mark: 'error', word: failedClosed(o) ? FAIL_CLOSED : 'Failed' };
      case 'starting':
        return { mark: 'starting', word: 'Waiting' };
      case 'idle':
        return { mark: 'idle', word: 'No viewers' };
      case 'unavailable':
        return { mark: 'degraded', word: 'Not available' };
      case 'unsupported_codec':
        return { mark: 'degraded', word: 'Unsupported codec' };
      default:
        return { mark: 'off', word: o.state === 'disabled' ? 'Disabled' : 'Stopped' };
    }
  }


/** A setting holds something: not unset, not empty text, not an empty list, not an object of nothing. */
export function hasValue(v: unknown): boolean {
  if (v === undefined || v === null || v === '') return false;
  if (Array.isArray(v)) return v.length > 0;
  if (typeof v === 'object') return Object.values(v as Obj).some(hasValue);
  return true;
}
