// The logic of the Transcoding tab of a stream (AD-75, task 13.13b.6): what the switch writes into
// the stream's `transcode` section, which part of the stream an output can carry and where it is
// then served, how much room this node has before the section is saved, and how the state of the
// worker is shown. Pure functions on plain config objects; the tab puts the results into the
// edit session of the stream, so the review dialog shows every change before it is written.
//
// No imports of components or stores: the unit tests load this file on its own (`ladder.ts` has no
// dependencies either).

import { uniqueId } from '../ids.ts';
import { PRESETS, renditionOf, type Preset } from './ladder.ts';

type Obj = Record<string, unknown>;

const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);

// ---- the presets -------------------------------------------------------------------------------

export type PresetKey = 'single' | 'ladder';

export interface InlinePreset {
  key: PresetKey;
  label: string;
  text: string;
}

/** What the off state offers: one converted picture, or an adaptive ladder. */
export const INLINE_PRESETS: InlinePreset[] = [
  {
    key: 'single',
    label: 'Copy the source tracks and change what you need',
    text: 'Video and audio start as copies of the source. Then encode a track or add video and audio tracks in the table.',
  },
  {
    key: 'ladder',
    label: 'Adaptive ladder (several qualities for HLS/DASH)',
    text: 'Several sizes of the same picture. HLS and DASH outputs offer all of them to players; other outputs carry the first one.',
  },
];

/** The rungs of the ladder preset, high to low (the same presets as the ladder helper). */
export const LADDER_RUNGS: Preset[] = PRESETS;

/** The id the single rendition gets. */
export const SINGLE_RENDITION = 'h264';

/** The rendition of the single preset: H.264 at the source size and AAC audio. */
export function singleRendition(): Obj {
  return {
    id: SINGLE_RENDITION,
    video: { codec: 'h264', rc: 'vbr', bitrate_kbps: 5000, max_bitrate_kbps: 7500, profile: 'high' },
    audio: { codec: 'aac', bitrate_kbps: 128 },
  };
}

/**
 * What a plain switch-on starts with: the video encoded as H.264 at the source size (so something
 * is transcoded and Save works at once) and the audio copied. `kbps` is the video bit rate, from
 * the measured source when there is one.
 */
export function defaultSection(kbps?: number | null): Obj {
  const rate = typeof kbps === 'number' && Number.isFinite(kbps) && kbps > 0 ? Math.min(20000, Math.max(1000, Math.round(kbps))) : 4000;
  return {
    renditions: [{ id: 'h264', video: { codec: 'h264', rc: 'vbr', bitrate_kbps: rate, max_bitrate_kbps: Math.round(rate * 1.5), profile: 'high' } }],
    audio: { codec: 'copy' },
  };
}

export interface StartOptions {
  preset: PresetKey;
  /** Keys of the rungs to include (ladder). */
  rungs?: string[];
  /** A `transcode_profiles[]` id that supplies the renditions instead of the preset. */
  profile?: string | null;
}

/**
 * The `transcode` section a switch-on starts with. A profile supplies the renditions itself, so
 * none are written then. The ids of the renditions are generated and unique; the person can edit
 * them (a rendition id appears in the address of its part: `tv~sd`).
 */
export function startSection(opts: StartOptions): Obj {
  if (opts.profile) return { profile: opts.profile };
  if (opts.preset === 'single') return { renditions: [singleRendition()] };
  const keys = opts.rungs && opts.rungs.length > 0 ? opts.rungs : LADDER_RUNGS.map((p) => p.key);
  const taken: string[] = [];
  const renditions = LADDER_RUNGS.filter((p) => keys.includes(p.key)).map((p) => {
    const r = renditionOf(p, { codec: 'h264' });
    const id = uniqueId(String(r.id), taken);
    taken.push(id);
    return { ...r, id };
  });
  return { renditions };
}

// ---- the state of the section ------------------------------------------------------------------

export type SectionState = 'none' | 'off' | 'on';

/** No section, a section that is switched off (the stream runs untranscoded) or one that is on. */
export function sectionState(t: unknown): SectionState {
  if (!isObj(t)) return 'none';
  return t.enabled === false ? 'off' : 'on';
}

/** The section switched off, with every other setting kept. */
export function switchedOff(t: Obj): Obj {
  return { ...t, enabled: false };
}

/** The section switched on again: the default of `enabled` is true, so the key goes away. */
export function switchedOn(t: Obj): Obj {
  const { enabled: _enabled, ...rest } = t;
  return rest;
}

/** The profile of the section in `profiles`, when it names one. */
export function profileOf(t: Obj | null | undefined, profiles: Obj[]): Obj | undefined {
  return t && typeof t.profile === 'string' ? profiles.find((p) => p.id === t.profile) : undefined;
}

/** The renditions of the section, else those of its profile; first is the primary one. */
export function renditionsOf(t: Obj | null | undefined, profiles: Obj[]): Obj[] {
  if (!t) return [];
  if (Array.isArray(t.renditions) && t.renditions.length > 0) return t.renditions as Obj[];
  const p = profileOf(t, profiles);
  return Array.isArray(p?.renditions) ? (p.renditions as Obj[]) : [];
}

/** The ids of the renditions, primary first. */
export function renditionIds(t: Obj | null | undefined, profiles: Obj[]): string[] {
  return renditionsOf(t, profiles)
    .map((r) => (typeof r.id === 'string' ? r.id : ''))
    .filter((id) => id !== '');
}

/** A rendition as a few words for a list: `1080p, H.264, 5000 kbit/s` or `copy`. */
export function renditionSummary(r: Obj): string {
  const v = r.video;
  if (v === 'copy') return 'video copied';
  if (!isObj(v)) return '';
  const codec = ({ h264: 'H.264', hevc: 'HEVC', mpeg2: 'MPEG-2', av1: 'AV1' } as Record<string, string>)[String(v.codec)] ?? String(v.codec ?? '');
  const size = typeof v.height === 'number' ? `${v.height}p` : 'source size';
  const rate = typeof v.bitrate_kbps === 'number' ? `${v.bitrate_kbps} kbit/s` : '';
  return [size, codec, rate].filter((x) => x !== '').join(', ');
}

// ---- outputs: which part of the stream they carry ----------------------------------------------

export interface RenditionChoice {
  /** The value stored in `rendition`; empty is "not set". */
  value: string;
  label: string;
  detail?: string;
}

const LADDER_OUTPUTS = new Set(['hls', 'dash']);

/**
 * What an output can carry. Not set means the whole ladder for HLS and DASH (one rendition: that
 * one) and the first rendition for every other type; a rendition id carries that one; `source` is
 * the stream before the transcoder.
 */
export function renditionChoices(type: string, ids: string[]): RenditionChoice[] {
  const first = ids[0];
  const ladder = LADDER_OUTPUTS.has(type) && ids.length > 1;
  const out: RenditionChoice[] = [
    ladder
      ? { value: '', label: 'All renditions (adaptive)', detail: `${ids.length} renditions in one ladder` }
      : { value: '', label: first ? `First rendition (${first})` : 'First rendition', detail: 'what the stream carries' },
  ];
  for (const id of ids) {
    if (id === first && !ladder && ids.length === 1) continue;
    out.push({ value: id, label: `Rendition ${id}${id === first ? ' (first)' : ''}` });
  }
  out.push({ value: 'source', label: 'Source (not transcoded)', detail: 'the stream before the transcoder' });
  return out;
}

/**
 * The id of the part of the stream that serves an output: the stream itself for the first
 * rendition (so its addresses do not change when transcoding is switched on), `<id>~source` for
 * the source and `<id>~<rendition>` for the other renditions.
 */
export function partIdOf(streamId: string, rendition: string | null | undefined, ids: string[]): string {
  if (!rendition) return streamId;
  if (rendition === 'source') return `${streamId}~source`;
  if (ids.length > 0 && rendition === ids[0]) return streamId;
  return `${streamId}~${rendition}`;
}

/** The default path an output gets on its part: shown in the form, `path` can set another. */
export function partPath(type: string, partId: string): string | null {
  switch (type) {
    case 'hls':
      return `/hls/${partId}`;
    case 'dash':
      return `/dash/${partId}`;
    case 'http_ts':
      return `/play/${partId}`;
    case 'icecast':
      return `/radio/${partId}`;
    case 'preview':
      return `/preview/${partId}.jpg`;
    default:
      return null;
  }
}

/** One line under the rendition select: what the choice means for this output. */
export function renditionHint(type: string, rendition: string | null | undefined, ids: string[], streamId: string): string {
  if (!rendition) {
    return LADDER_OUTPUTS.has(type) && ids.length > 1
      ? 'Players choose between all renditions. The address is the same as without transcoding.'
      : 'Carries what the stream carries. The address is the same as without transcoding.';
  }
  const part = partIdOf(streamId, rendition, ids);
  if (part === streamId) return 'Carries the first rendition. The address is the same as without transcoding.';
  const path = partPath(type, part);
  return rendition === 'source'
    ? `Carries the picture as it arrives, before transcoding.${path ? ` Without a path of its own it is served at ${path}.` : ''}`
    : `Carries this rendition only.${path ? ` Without a path of its own it is served at ${path}.` : ''}`;
}

// ---- capacity ----------------------------------------------------------------------------------

/** The part of `GET /transcoding/capabilities` the estimate reads. */
export interface GpuLike {
  id: string;
  enabled: boolean;
  degraded: boolean;
  max_sessions: number;
  sessions: number;
  name?: string | null;
}

export interface WorkerLike {
  id: string;
  state: string;
}

export interface Capacity {
  /** ffmpeg processes the stream needs (always one worker). */
  processes: number;
  /** GPU sessions the stream may need (0 for software); an upper estimate. */
  gpuSessions: number;
  freeProcesses: number | null;
  freeGpuSessions: number | null;
  /** `ok`: fits; `warn`: some of it will queue or fall back; `bad`: it will not start. */
  level: 'ok' | 'warn' | 'bad';
  /** Sentences for the panel, in order. */
  lines: string[];
}

/** Default of `max_processes` (the schema's default), for a config that does not set it. */
export const DEFAULT_MAX_PROCESSES = 8;

const RUNNING_STATES = new Set(['starting', 'running', 'backoff']);

/**
 * What switching transcoding on asks of this node, against what is free now. The estimate is
 * upper: one GPU session to decode plus one for each rendition that is encoded. The worker of the
 * stream itself (`<stream>~transcode`) is left out of what is taken, since saving replaces it.
 */
export function capacityOf(args: {
  streamId: string;
  section: Obj | null | undefined;
  profiles: Obj[];
  gpus: GpuLike[];
  workers: WorkerLike[];
  maxProcesses: number | undefined;
}): Capacity {
  const { streamId, section, profiles, gpus, workers } = args;
  const renditions = renditionsOf(section, profiles);
  const encoded = renditions.filter((r) => r.video !== 'copy').length;
  const profile = profileOf(section, profiles);
  const hw = String(section?.hw ?? profile?.hw ?? 'auto');
  const device = String(section?.device ?? profile?.device ?? 'auto');
  const onFull = String(section?.on_full ?? profile?.on_full ?? 'cpu');

  const usesGpu = hw !== 'none' && encoded > 0;
  const gpuSessions = usesGpu ? encoded + 1 : 0;

  const limit = args.maxProcesses ?? DEFAULT_MAX_PROCESSES;
  const taken = workers.filter((w) => w.id !== `${streamId}~transcode` && RUNNING_STATES.has(w.state)).length;
  const freeProcesses = Math.max(0, limit - taken);

  const usable = gpus.filter((g) => g.enabled && !g.degraded && (device === 'auto' || g.id === device || g.id === `nvidia:${device}`));
  const freeGpuSessions = usesGpu ? usable.reduce((n, g) => n + Math.max(0, g.max_sessions - g.sessions), 0) : null;

  const lines: string[] = [];
  let level: Capacity['level'] = 'ok';
  lines.push(
    gpuSessions > 0
      ? `Needs one transcoder process and up to ${gpuSessions} GPU ${gpuSessions === 1 ? 'session' : 'sessions'}.`
      : encoded > 0
        ? 'Needs one transcoder process. Encoding in software uses the CPU only.'
        : 'Needs one transcoder process. Nothing is encoded: every rendition copies the source.',
  );
  lines.push(`This node has ${freeProcesses} of ${limit} process slots free${freeGpuSessions !== null ? ` and ${freeGpuSessions} GPU ${freeGpuSessions === 1 ? 'session' : 'sessions'} free` : ''}.`);

  if (freeProcesses < 1) {
    level = 'warn';
    lines.push('No process slot is free: the transcoder waits in the queue until one is, and the stream has no picture meanwhile.');
  }
  if (usesGpu && freeGpuSessions !== null && usable.length === 0 && hw !== 'auto') {
    level = 'bad';
    lines.push('No GPU of this node can take it.');
  } else if (usesGpu && freeGpuSessions !== null && freeGpuSessions < gpuSessions && (usable.length > 0 || hw !== 'auto')) {
    if (onFull === 'fail') {
      level = 'bad';
      lines.push('Not every rendition fits on the GPUs and the setting for a full GPU is to fail: the transcoder will not start.');
    } else if (onFull === 'split') {
      if (level === 'ok') level = 'warn';
      lines.push('Not every rendition fits on the GPUs: the ones that do not fit are encoded on a second device.');
    } else {
      if (level === 'ok') level = 'warn';
      lines.push('Not every rendition fits on the GPUs: the ones that do not fit are encoded on the CPU.');
    }
  }
  return { processes: 1, gpuSessions, freeProcesses, freeGpuSessions, level, lines };
}

// ---- state -------------------------------------------------------------------------------------

/** Below this speed a worker falls behind real time and the speed is shown in amber. */
export const SLOW_SPEED = 0.95;

/** Whether the speed of a running worker is below real time. */
export function isSlow(state: string | undefined, speed: number | null | undefined): boolean {
  return state === 'running' && typeof speed === 'number' && speed < SLOW_SPEED;
}

export type Tone = 'ok' | 'warn' | 'bad' | 'muted';

const STATE_TONE: Record<string, Tone> = {
  running: 'ok',
  starting: 'warn',
  queued: 'warn',
  backoff: 'warn',
  idle: 'muted',
  disabled: 'muted',
  unknown: 'muted',
  failed: 'bad',
  unavailable: 'bad',
  waiting_for_device: 'bad',
};

/** The colour family of a worker or rendition state. */
export const toneOf = (state: string | undefined): Tone => STATE_TONE[state ?? ''] ?? 'muted';

/** The badge of the stream list and of the stream header: `Transcoded · 3 renditions`. */
export function badgeText(t: { renditions: number } | null | undefined): string {
  if (!t) return '';
  return `Transcoded · ${t.renditions} ${t.renditions === 1 ? 'rendition' : 'renditions'}`;
}

// ---- review ------------------------------------------------------------------------------------

export type ReviewKind = 'on' | 'off' | 'edit' | null;

/**
 * What a change does to the transcoding of the stream, for the note in the review dialog:
 * switched on or off (the stream restarts once), or only changed (the worker restarts).
 */
export function reviewKind(before: unknown, after: unknown): ReviewKind {
  const b = isObj(before) ? before.transcode : undefined;
  const a = isObj(after) ? after.transcode : undefined;
  if (JSON.stringify(b ?? null) === JSON.stringify(a ?? null)) return null;
  const was = sectionState(b) === 'on';
  const now = sectionState(a) === 'on';
  if (!was && now) return 'on';
  if (was && !now) return 'off';
  return was && now ? 'edit' : null;
}

/** The sentences of the note: what the change does and what stays the same. */
export function reviewNote(kind: ReviewKind): string[] {
  switch (kind) {
    case 'on':
      return [
        'Transcoding replaces what viewers get on this stream. It restarts the stream once, because its inputs move behind the transcoder.',
        'The stream keeps its id and its play URLs. The codec, picture and PIDs that viewers and receivers get change.',
      ];
    case 'off':
      return [
        'The stream goes back to what its inputs deliver, untranscoded. It restarts once.',
        'The stream keeps its id and its play URLs. Its transcoding settings are kept for later.',
      ];
    case 'edit':
      return ['The transcoder restarts with the new settings; viewers see a short interruption. The stream keeps its id and its play URLs.'];
    default:
      return [];
  }
}

// ---- analysis ----------------------------------------------------------------------------------

export interface PartLike {
  id: string;
  role: string;
  rendition?: string | null;
  primary?: boolean;
}

export interface AnalysisSource {
  /** `out` (the first rendition), an input id or `part:<part>`. */
  key: string;
  label: string;
  /** The `part` query of the analyzer routes; none for the outgoing stream and for inputs. */
  part?: string;
}

/**
 * The analyzers of a stream that is transcoded: its inputs (raw), the picture before the
 * transcoder and the picture after it, one per rendition. The first rendition is the stream's own
 * analyzer, so it needs no `part`.
 */
export function analysisSources(parts: PartLike[], inputIds: string[]): AnalysisSource[] {
  const out: AnalysisSource[] = [];
  for (const id of inputIds) out.push({ key: id, label: `Input (raw) ${id}` });
  if (parts.some((p) => p.role === 'source')) out.push({ key: 'part:source', label: 'Before transcoding', part: 'source' });
  const renditions = parts.filter((p) => p.role === 'rendition');
  const primary = renditions.find((p) => p.primary) ?? renditions[0];
  for (const p of renditions) {
    const id = p.rendition ?? p.id;
    out.push(
      p === primary
        ? { key: 'out', label: `After transcoding: ${id}` }
        : { key: `part:${id}`, label: `After transcoding: ${id}`, part: id },
    );
  }
  return out;
}

/** The query string of an analyzer route for a source; empty for the outgoing stream. */
export function partQuery(source: AnalysisSource | undefined): string {
  return source?.part ? `?part=${encodeURIComponent(source.part)}` : '';
}

// ---- rows of the status table ------------------------------------------------------------------

const PART_STATE: Record<string, { label: string; tone: Tone }> = {
  onair: { label: 'On air', tone: 'ok' },
  starting: { label: 'Starting', tone: 'warn' },
  error: { label: 'No picture', tone: 'bad' },
  idle: { label: 'Idle', tone: 'muted' },
  off: { label: 'Off', tone: 'muted' },
};

/** The state of the part that carries a rendition, as a word and a colour family. */
export function partState(state: string | undefined): { label: string; tone: Tone } {
  return PART_STATE[state ?? ''] ?? { label: state ?? '-', tone: toneOf(state) };
}

const FALLBACK_STATE: Record<string, { label: string; tone: Tone }> = {
  waiting: { label: 'Fallback waits for the first run', tone: 'muted' },
  rendering: { label: 'Fallback rendering', tone: 'warn' },
  ready: { label: 'Fallback ready', tone: 'ok' },
  failed: { label: 'Fallback failed', tone: 'bad' },
};

/**
 * The fallback of one rendition as the renditions table shows it, from the worker's status
 * (`renditions[].fallback` of `GET /transcoders/{id}`); `null` when the rendition has none.
 */
export function fallbackOf(
  worker: { renditions?: { id: string; fallback?: { state: string; error?: string | null } | null }[] } | null | undefined,
  rendition: string,
): { label: string; tone: Tone; error?: string } | null {
  const f = worker?.renditions?.find((r) => r.id === rendition)?.fallback;
  if (!f) return null;
  const meta = FALLBACK_STATE[f.state] ?? { label: `Fallback ${f.state}`, tone: toneOf(f.state) };
  return f.error ? { ...meta, error: f.error } : meta;
}

/** Where a rendition is encoded: `CPU`, `nvenc on nvidia:0`; `-` while nothing runs. */
export function pipelineOf(r: { encoder?: string | null; hw?: string | null; device?: string | null }): string {
  if (!r.encoder && !r.hw) return '-';
  if (!r.hw || r.hw === 'none') return 'CPU';
  return `${r.hw}${r.device ? ` on ${r.device}` : ''}`;
}

/** Whether the section holds a burn-in text with a name (the ones that can change on air). */
export function hasLiveText(t: Obj | null | undefined): boolean {
  if (!t) return false;
  const named = (list: unknown) => Array.isArray(list) && list.some((b) => isObj(b) && b.type === 'text' && typeof b.name === 'string' && b.name !== '');
  if (named(t.burn)) return true;
  const renditions = Array.isArray(t.renditions) ? (t.renditions as Obj[]) : [];
  return renditions.some((r) => isObj(r.video) && named(r.video.burn));
}

// ---- archive -----------------------------------------------------------------------------------

/**
 * What the archive of a stream that is transcoded records, in a sentence for the Archive tab: the
 * first rendition (default) or the source. Nothing for a stream that is not transcoded.
 */
export function archiveRecords(t: Obj | null | undefined, profiles: Obj[]): string | null {
  if (sectionState(t) !== 'on' || !t) return null;
  if (t.record === 'source') {
    return 'This stream is transcoded. The archive records the source: the picture as it arrives, before transcoding. Catch-up plays that picture at its own bit rate.';
  }
  const first = renditionIds(t, profiles)[0];
  return `This stream is transcoded. The archive records the first rendition${first ? ` (${first})` : ''}, as viewers get it, under the stream's own name. Catch-up is one bit rate, whatever the ladder offers live.`;
}
