// What the dashboard reads from the running config (GET /config): the per-stream settings the
// stream table needs but the live rows do not carry (input priority, processing, outputs).
// The server sends the config with secrets redacted.

export interface CfgInput {
  id: string;
  type: string;
  enabled?: boolean;
  pnr?: number;
  [key: string]: unknown;
}

export interface CfgOutput {
  id: string;
  type: string;
  enabled?: boolean;
  [key: string]: unknown;
}

export interface CfgStream {
  id: string;
  name?: string;
  inputs: CfgInput[];
  outputs?: CfgOutput[];
  backup?: { mode?: string; [key: string]: unknown };
  processing?: {
    psi?: string;
    set_pnr?: number;
    set_tsid?: number;
    drop_pids?: unknown[];
    keep_pids?: unknown[];
    pid_map?: unknown[];
    languages?: { audio?: string[] };
    service?: { name?: string };
    scte35?: { pid?: number; insert?: boolean };
    [key: string]: unknown;
  };
  on_demand?: { idle_timeout_s?: number };
  [key: string]: unknown;
}

/** The `streams` of a `GET /config` body, by id. */
export function streamsOf(config: unknown): Record<string, CfgStream> {
  const out: Record<string, CfgStream> = {};
  const list = (config as { streams?: unknown } | null)?.streams;
  if (!Array.isArray(list)) return out;
  for (const s of list as CfgStream[]) {
    if (s && typeof s.id === 'string') out[s.id] = { ...s, inputs: s.inputs ?? [] };
  }
  return out;
}

/** Short, secret-free address of an input or output (mirrors the server's `target_of`). */
export function targetOf(item: { type: string; [key: string]: unknown }): string {
  const str = (key: string): string | undefined => {
    const v = item[key];
    return typeof v === 'string' && v !== '' ? v : undefined;
  };
  const port = typeof item.port === 'number' ? `:${item.port}` : '';
  switch (item.type) {
    case 'udp': {
      const scheme = item.rtp === true ? 'rtp' : 'udp';
      const address = str('address');
      return address ? `${scheme}://${address}${port}` : scheme;
    }
    case 'http':
    case 'hls':
    case 'rtsp': {
      const url = str('url');
      if (!url) return item.type;
      // Drop credentials and the query string.
      return url.replace(/\/\/[^/@]*@/, '//').replace(/\?.*$/, '');
    }
    case 'srt':
      return `srt ${str('mode') ?? 'caller'} ${str('host') ?? '0.0.0.0'}${port}`;
    case 'rist':
      return `rist ${str('mode') ?? 'caller'} ${str('host') ?? '0.0.0.0'}${port}`;
    case 'http_ts':
      return str('path') ?? '';
    case 'capture':
      return str('video_device') ?? 'capture';
    default:
      return str('path') ?? item.type;
  }
}

/** Readable type name for badges. */
export function kindLabel(type: string): string {
  switch (type) {
    case 'http_ts':
      return 'HTTP-TS';
    default:
      return type.toUpperCase();
  }
}

/** Lines for the "Processing" column of a stream. */
export function processingLines(cfg: CfgStream | undefined): string[] {
  const lines: string[] = [];
  if (!cfg) return lines;
  const p = cfg.processing ?? {};
  const pnr = p.set_pnr ?? cfg.inputs.find((i) => typeof i.pnr === 'number')?.pnr;
  if (pnr !== undefined) lines.push(`Program ${pnr}`);
  const keep = p.keep_pids?.length ?? 0;
  const drop = p.drop_pids?.length ?? 0;
  const remap = p.pid_map?.length ?? 0;
  const filter: string[] = [];
  if (keep > 0) filter.push(`${keep} PIDs kept`);
  if (drop > 0) filter.push(`${drop} PIDs dropped`);
  if (remap > 0) filter.push(`${remap} PIDs remapped`);
  if (filter.length > 0) lines.push(filter.join(', '));
  if (p.languages?.audio && p.languages.audio.length > 0) lines.push(`Audio: ${p.languages.audio.join(', ')}`);
  lines.push(p.psi === 'passthrough' ? 'PSI passed through' : 'PSI regenerated');
  return lines;
}
