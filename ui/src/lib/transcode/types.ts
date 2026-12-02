// Types of the transcoder status API (`GET /transcoders`, task 13.4) and small helpers for the
// Transcoders pages. The status is not part of the generated API types (it is only serialised on
// the Rust side), so it is described here.

export type TranscoderState =
  | 'idle'
  | 'queued'
  | 'starting'
  | 'running'
  | 'backoff'
  | 'failed'
  | 'unavailable'
  | 'disabled'
  | 'waiting_for_device';

export interface TcProgress {
  frame?: number | null;
  fps?: number | null;
  speed?: number | null;
  bitrate_kbps?: number | null;
  drop_frames?: number | null;
  dup_frames?: number | null;
  at_ms: number;
}

export interface TcRendition {
  id: string;
  /** Consumers: the readers of this rendition (streams with a `transcode` input for it). */
  subscribers: number;
  chunks: number;
  bytes: number;
  dropped_bytes: number;
  last_output_ms?: number | null;
  encoder?: string | null;
  notes: string[];
  /** The fallback of a rendition of a stream that is transcoded itself (AD-75a); absent without one. */
  fallback?: TcFallback | null;
}

/** What plays on a rendition while the worker is down: `waiting` until a worker ran once. */
export interface TcFallback {
  state: 'waiting' | 'rendering' | 'ready' | 'failed' | string;
  /** Why the last render failed. */
  error?: string | null;
}

export interface TcLogLine {
  at_ms: number;
  text: string;
}

export interface TcStats {
  starts: number;
  failures: number;
  stdin_stalls: number;
  output_stalls: number;
  input_chunks: number;
  input_bytes: number;
  input_lagged: number;
  input_dropped: number;
  panics: number;
  timeline_jumps: number;
}

export interface TcStatus {
  id: string;
  /** `standalone` (an entry of `transcoders[]`) or `inline` (the transcoder of a stream). */
  kind?: 'standalone' | 'inline';
  /** For `inline`: the stream that is transcoded. */
  stream?: string | null;
  source: string;
  enabled: boolean;
  state: TranscoderState;
  reason?: string | null;
  since_ms: number;
  pid?: number | null;
  started_ms?: number | null;
  restarts: number;
  retry_at_ms?: number | null;
  progress?: TcProgress | null;
  renditions: TcRendition[];
  stats: TcStats;
  command: string[];
  notes: string[];
  hw?: string | null;
  device?: string | null;
  split_device?: string | null;
  decoder?: string | null;
  sw_hops: string[];
  log: TcLogLine[];
}

/** One rendition of a stream that is transcoded (`GET /streams/{id}/transcode`). */
export interface InlineRendition {
  id: string;
  /** The part that carries it (the stream's own id for the first rendition). */
  stream: string;
  primary: boolean;
  state: string;
  encoder?: string | null;
  hw?: string | null;
  device?: string | null;
  fps?: number | null;
  speed?: number | null;
  bitrate_kbps: number;
  /** Parts that read the rendition from the worker. */
  readers: number;
  sessions: number;
  notes: string[];
  last_error?: string | null;
}

/** `GET /streams/{id}/transcode`: the worker and the renditions of a stream that is transcoded. */
export interface StreamTranscodeStatus {
  kind: 'inline';
  stream: string;
  /** The worker; null on a server without transcoders. */
  transcoder: TcStatus | null;
  renditions: InlineRendition[];
}

/** How a state is shown: the label and the colour family of the pill. */
export const STATE_META: Record<TranscoderState, { label: string; tone: 'ok' | 'warn' | 'bad' | 'muted' }> = {
  running: { label: 'Running', tone: 'ok' },
  starting: { label: 'Starting', tone: 'warn' },
  queued: { label: 'Queued', tone: 'warn' },
  idle: { label: 'Idle', tone: 'muted' },
  backoff: { label: 'Waiting to retry', tone: 'warn' },
  failed: { label: 'Failed', tone: 'bad' },
  unavailable: { label: 'Unavailable', tone: 'bad' },
  disabled: { label: 'Disabled', tone: 'muted' },
  waiting_for_device: { label: 'Waiting for the device', tone: 'bad' },
};

/** What `idle` means, for people who wonder why nothing runs. */
export function idleHint(state: TranscoderState): string | null {
  if (state === 'idle') return 'A transcoder runs while a rendition has a viewer or another reader. Nothing asks for one now.';
  if (state === 'queued') return 'Waiting for a free GPU session or a free process slot.';
  return null;
}

type Obj = Record<string, unknown>;

/** The streams that read a rendition: the streams whose inputs are `transcode` inputs for it. */
export function consumersOf(cfg: unknown, transcoder: string, rendition: string): string[] {
  const streams = (cfg as Obj | null)?.streams;
  if (!Array.isArray(streams)) return [];
  const out: string[] = [];
  for (const s of streams as Obj[]) {
    const inputs = Array.isArray(s.inputs) ? (s.inputs as Obj[]) : [];
    if (inputs.some((i) => i.type === 'transcode' && i.transcoder === transcoder && i.rendition === rendition)) {
      if (typeof s.id === 'string') out.push(s.id);
    }
  }
  return out;
}

/** The speed as `1.02x`, `-` when unknown. */
export function speedText(v: number | null | undefined): string {
  return v == null ? '-' : `${v.toFixed(2)}x`;
}

/** The frame rate with one decimal. */
export function fpsText(v: number | null | undefined): string {
  return v == null ? '-' : v.toFixed(1);
}

/** The pipeline in one short line: `nvenc on nvidia:0`, `software`. */
export function pipelineText(s: TcStatus): string {
  const hw = s.hw && s.hw !== 'none' ? s.hw : 'software';
  const on = s.device ? ` on ${s.device}${s.split_device ? ` + ${s.split_device}` : ''}` : '';
  return `${hw}${on}`;
}

/** What the dashboard knows of one transcoder: the stored settings of the config. */
export interface TcConfig {
  id: string;
  source: string;
  enabled?: boolean;
  profile?: string | null;
  renditions?: { id: string; video: unknown; audio?: unknown }[];
  burn?: { type: string; name?: string | null; text?: string | null; position?: string | null }[];
  [key: string]: unknown;
}

// ---- the converter between the two models (`POST .../convert/...`, task 13.13b.8) ----------------

/** What stops a conversion. A confirmable blocker can be accepted (it then becomes a note). */
export interface ConvertBlocker {
  code: string;
  path: string;
  message: string;
  confirmable: boolean;
}

/** Something that changes without breaking anything. */
export interface ConvertNote {
  code: string;
  path: string;
  message: string;
}

/** One thing the conversion changes, in order. */
export interface ConvertChange {
  path: string;
  message: string;
}

/**
 * The proposal of a conversion. `config` is the running config with the conversion applied: the
 * body of `POST /config/plan` and `PUT /config`. Nothing is written by asking for it.
 */
export interface Conversion {
  /** The model the config has after it: `inline` (the stream is transcoded) or `standalone`. */
  kind: 'inline' | 'standalone';
  stream: string;
  transcoder: string;
  applicable: boolean;
  config: Record<string, unknown>;
  changes: ConvertChange[];
  blockers: ConvertBlocker[];
  notes: ConvertNote[];
}
