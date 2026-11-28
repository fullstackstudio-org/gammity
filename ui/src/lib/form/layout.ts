// What the stream editor shows first for each kind of input and output; the rest of a type's
// settings sit under "More options". Keys not listed here still appear there, so a setting of
// the schema is never unreachable.

import type { SchemaModel, Node } from '../schema';

export const PRIMARY: Record<string, string[]> = {
  'Input:udp': ['id', 'address', 'port', 'source', 'interface', 'priority', 'pnr', 'rtp'],
  'Input:http': ['id', 'url', 'priority', 'pnr', 'timeout_s'],
  'Input:hls': ['id', 'url', 'variant', 'priority', 'pnr'],
  'Input:srt': ['id', 'mode', 'host', 'port', 'passphrase', 'streamid', 'latency_ms', 'priority', 'pnr'],
  'Input:file': ['id', 'path', 'loop', 'pace', 'priority', 'pnr'],
  'Output:udp': ['id', 'address', 'port', 'interface', 'ttl', 'rtp', 'cbr_kbps'],
  'Output:http_ts': ['id', 'path', 'max_clients'],
  'Output:hls': ['id', 'path', 'segment_s', 'window', 'container'],
  'Output:dash': ['id', 'path', 'segment_s', 'window'],
  'Output:srt': ['id', 'mode', 'host', 'port', 'passphrase', 'streamid', 'latency_ms', 'max_clients'],
  'Output:preview': ['id', 'mode', 'path', 'interval_s', 'width'],
  Processing: ['set_pnr', 'set_tsid', 'set_onid', 'service', 'pid_layout', 'pid_map', 'drop_pids', 'keep_pids', 'languages', 'psi'],
  StreamEpg: ['source', 'channel', 'xmltv_id'],
  PlayPolicy: ['require', 'allow', 'deny', 'backend'],
  Psi: ['mode', 'cat', 'nit', 'eit', 'tdt'],
  MuxNit: ['mode', 'scope', 'lcn', 'descriptors'],
  MuxPids: ['mode', 'start', 'block'],
  Backup: ['mode', 'on_all_failed', 'fail_on', 'down_after_s', 'return_after_s'],
};

/** Types offered when adding an input or output (the reserved ones stay out of the menu). */
export const OFFERED: Record<string, string[]> = {
  Input: ['udp', 'http', 'hls', 'srt', 'file'],
  Output: ['udp', 'http_ts', 'hls', 'dash', 'srt', 'preview'],
};

export const TYPE_LABEL: Record<string, string> = {
  udp: 'UDP or RTP',
  http: 'HTTP',
  hls: 'HLS',
  srt: 'SRT',
  file: 'File',
  dvb: 'DVB (reserved)',
  stream: 'Another stream (reserved)',
  http_ts: 'HTTP-TS',
  dash: 'DASH',
  preview: 'Preview',
};

export const SINGULAR: Record<string, string> = { inputs: 'input', outputs: 'output' };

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
  if (item.id === undefined) {
    const base = tag === 'http_ts' ? 'http' : tag;
    let id = base;
    for (let n = 2; taken.includes(id); n += 1) id = `${base}-${n}`;
    item.id = id;
  }
  return item;
}
