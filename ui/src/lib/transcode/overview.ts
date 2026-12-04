// The logic of the Transcoders page for both models (task 13.13b.7): which workers the list shows
// under a filter, what the "Transcode streams" helper writes (the stream's own `transcode` section
// by default), which streams it offers, and how the review of a conversion between the two models
// reads. Pure functions on plain objects; the pages put the results into their edit session, so the
// review dialog shows every change before it is written.
//
// No imports of components or stores: the unit tests load this file on its own.

import { sectionState, startSection, renditionIds, type StartOptions } from './inline.ts';
import type { ConvertBlocker, Conversion, TcStatus, TranscoderState } from './types.ts';

type Obj = Record<string, unknown>;

// ---- the list: both kinds ----------------------------------------------------------------------

/** The two models: the stream itself is transcoded, or separate streams carry the renditions. */
export type Model = 'stream' | 'separate';

/** The part of a worker status the list needs. */
export interface WorkerRow {
  id: string;
  kind?: 'standalone' | 'inline';
  stream?: string | null;
  state: string;
  device?: string | null;
  split_device?: string | null;
}

/** Which model a worker belongs to: only the transcoder of a stream's own section is `inline`. */
export const modelOf = (t: { kind?: string }): Model => (t.kind === 'inline' ? 'stream' : 'separate');

/** The word in the Kind column. */
export const modelLabel = (m: Model): string => (m === 'stream' ? 'In the stream itself' : 'Separate streams');

/** What the page shows a row as: the stream's id for the first model, the transcoder's for the second. */
export function rowName(t: WorkerRow): string {
  return t.kind === 'inline' && t.stream ? t.stream : t.id;
}

/** The devices a worker uses (`nvidia:0`, plus a second one when the pipeline is split). */
export function devicesOf(t: WorkerRow): string[] {
  return [t.device, t.split_device].filter((d): d is string => typeof d === 'string' && d !== '');
}

export interface ListFilter {
  /** `all`, or the model. */
  kind: 'all' | Model;
  /** A state key, or empty for any. */
  state: string;
  /** A device id, `none` (software) or empty for any. */
  gpu: string;
}

export const NO_FILTER: ListFilter = { kind: 'all', state: '', gpu: '' };

/** How many filters are set (for the toolbar). */
export const filtersSet = (f: ListFilter): number => (f.kind !== 'all' ? 1 : 0) + (f.state !== '' ? 1 : 0) + (f.gpu !== '' ? 1 : 0);

export function filterRows<T extends WorkerRow>(rows: T[], f: ListFilter): T[] {
  return rows.filter((r) => {
    if (f.kind !== 'all' && modelOf(r) !== f.kind) return false;
    if (f.state !== '' && r.state !== f.state) return false;
    if (f.gpu === 'none') return devicesOf(r).length === 0;
    if (f.gpu !== '' && !devicesOf(r).includes(f.gpu)) return false;
    return true;
  });
}

/** The devices the filter offers: every device a row uses plus the known GPUs, sorted. */
export function deviceChoices(rows: WorkerRow[], known: string[] = []): string[] {
  return [...new Set([...known, ...rows.flatMap(devicesOf)])].sort();
}

/**
 * Whether the separate-streams model is offered (`GET /transcoding/capabilities`): the setting is
 * on, or the config already has `transcoders[]`. Unknown (no answer yet) counts as not offered, so
 * the default model is never hidden behind the alternative; a server that does not know the field
 * offers it, as it always did.
 */
export function separateOffered(caps: { separate_streams?: { offered: boolean } } | null | undefined): boolean {
  if (!caps) return false;
  return caps.separate_streams ? caps.separate_streams.offered : true;
}

// ---- the helper "Transcode streams" ------------------------------------------------------------

/** The sentence every place that creates separate streams says (owner decision 3). */
export const SEPARATE_CREATES = 'This creates new streams (one per rendition), separate from the source stream.';

/** The two ways, in words for the helper. */
export const MODEL_TEXT: Record<Model, { label: string; text: string }> = {
  stream: {
    label: 'Transcode the stream itself',
    text: 'The stream is converted: one id, one page and the same play URLs as before. Use this unless the renditions must be channels of their own.',
  },
  separate: {
    label: 'Create separate rendition streams',
    text:
      `${SEPARATE_CREATES} Use it when the untranscoded channel and the renditions must be different channels (own ids, access, EPG or DVR per rendition), ` +
      'when one source feeds several independent ladders, or when renditions need different processing or outputs.',
  },
};

export interface CandidateStream {
  id: string;
  name: string;
  /** Why it cannot be picked; null when it can. */
  reason: string | null;
}

const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);
const inputsOf = (s: Obj): Obj[] => (Array.isArray(s.inputs) ? (s.inputs as unknown[]).filter(isObj) : []);

/** A rendition stream of the separate model: it reads a transcoder. */
export const isRenditionStream = (s: Obj): boolean => inputsOf(s).some((i) => i.type === 'transcode');

/**
 * The streams a transcode can be put on: everything except the rendition streams of the other
 * model (they read a transcoder already). A stream that has a `transcode` section is listed but
 * cannot be picked: a stream cannot be both.
 */
export function candidateStreams(streams: Obj[], query = ''): CandidateStream[] {
  const q = query.trim().toLowerCase();
  const out: CandidateStream[] = [];
  for (const s of streams) {
    if (isRenditionStream(s)) continue;
    const id = String(s.id);
    const name = typeof s.name === 'string' ? s.name : '';
    if (q !== '' && !`${id} ${name}`.toLowerCase().includes(q)) continue;
    out.push({ id, name, reason: sectionState(s.transcode) === 'none' ? null : 'Already transcoded' });
  }
  return out;
}

export interface InlineHelperOptions extends StartOptions {
  codec?: 'h264' | 'hevc' | 'av1';
  hw?: string;
}

/**
 * The `transcode` section the helper puts on every picked stream. A profile supplies the renditions
 * itself. For the other presets the codec is set on every rendition, and a hardware family other
 * than `auto` is written (auto is the default, so it stays out of the config).
 */
export function inlineSection(opts: InlineHelperOptions): Obj {
  const section = startSection(opts);
  if (!opts.profile && (opts.codec === 'hevc' || opts.codec === 'av1')) {
    const codec = opts.codec;
    section.renditions = (section.renditions as Obj[]).map((r) => {
      const v: Obj = isObj(r.video) ? { ...r.video } : {};
      v.codec = codec;
      delete v.profile;
      const rate = v.bitrate_kbps;
      if (typeof rate === 'number') {
        // HEVC needs about 60% of the H.264 bitrate for the same picture, AV1 about half.
        const lower = Math.round(rate * (codec === 'av1' ? 0.5 : 0.6));
        v.bitrate_kbps = lower;
        if (typeof v.max_bitrate_kbps === 'number') v.max_bitrate_kbps = Math.round(lower * 1.5);
      }
      return { ...r, video: v };
    });
  }
  if (opts.hw && opts.hw !== 'auto') section.hw = opts.hw;
  return section;
}

/**
 * Puts `make()` as the `transcode` section on the streams `ids` of `list` (changed in place) and
 * returns the ids that got it. A stream that is missing, already has a section or is a rendition
 * stream is left alone.
 */
export function addTranscode(list: Obj[], ids: string[], make: () => Obj): string[] {
  const done: string[] = [];
  for (const id of ids) {
    const s = list.find((x) => x.id === id);
    if (!s || sectionState(s.transcode) !== 'none' || isRenditionStream(s)) continue;
    s.transcode = make();
    done.push(id);
  }
  return done;
}

/** What the section makes, in a few words for the preview: `4 renditions (1080p, 720p, 480p, 360p)`. */
export function inlineSummary(section: Obj, profiles: Obj[]): string {
  const ids = renditionIds(section, profiles);
  const n = ids.length;
  const fromProfile = typeof section.profile === 'string' && !Array.isArray(section.renditions);
  const what = fromProfile ? `profile ${String(section.profile)}` : `${n} ${n === 1 ? 'rendition' : 'renditions'}`;
  return n > 0 ? `${what} (${ids.join(', ')})` : what;
}

// ---- the conversion ----------------------------------------------------------------------------

/** The route that proposes a conversion; `id` is the transcoder (to a stream) or the stream (to separate). */
export function convertPath(target: 'inline' | 'standalone', id: string): string {
  const e = encodeURIComponent(id);
  return target === 'inline' ? `/transcoders/${e}/convert/inline` : `/streams/${e}/transcode/convert/standalone`;
}

/** The title and the two sentences that say what a conversion does, for the dialog. */
export const CONVERT_COPY: Record<'inline' | 'standalone', { title: string; lead: string }> = {
  inline: {
    title: 'Convert to stream transcoding',
    lead:
      'The source stream gets the transcoding itself and the separate rendition streams are removed. The outputs of the renditions move onto the stream ' +
      'and keep their addresses, so every viewer URL and push target keeps working.',
  },
  standalone: {
    title: 'Convert to separate streams',
    lead:
      'The stream becomes the untranscoded source of a transcoder, and every rendition gets a stream of its own. ' +
      'The outputs keep their addresses, so every viewer URL and push target keeps working.',
  },
};

/** Keeps every confirmable blocker that was ever shown, so its checkbox stays after it is confirmed. */
export function rememberConfirmable(seen: ConvertBlocker[], blockers: ConvertBlocker[]): ConvertBlocker[] {
  const out = [...seen];
  for (const b of blockers) if (b.confirmable && !out.some((x) => x.code === b.code)) out.push(b);
  return out;
}

/** The blockers that cannot be confirmed: they stay, whatever the person ticks. */
export const hardBlockers = (c: Conversion): ConvertBlocker[] => c.blockers.filter((b) => !b.confirmable);

/** A conversion may only go on to the review of the config diff when the server says nothing blocks it. */
export const canContinue = (c: Conversion | null): boolean => !!c && c.applicable && c.blockers.length === 0;

/** The body of the request: the confirmable blockers the person ticked. */
export const convertBody = (confirm: string[]): { confirm: string[] } => ({ confirm: [...confirm] });

/** Where the person lands after a saved conversion: the stream's tab, or the converted transcoder. */
export function afterConvert(c: Conversion): { kind: 'stream' | 'transcoder'; id: string } {
  return c.kind === 'inline' ? { kind: 'stream', id: c.stream } : { kind: 'transcoder', id: c.transcoder };
}

// ---- the summary strip -------------------------------------------------------------------------

/** The four groups the summary strip counts: what a transcoder is doing, in one word. */
export type StateGroup = 'running' | 'starting' | 'failed' | 'idle';

export const STATE_GROUPS: StateGroup[] = ['running', 'starting', 'failed', 'idle'];

/** The group of a worker state: running, on its way (starting, queued, retrying), broken, or at rest. */
export function stateGroup(state: string): StateGroup {
  switch (state) {
    case 'running':
      return 'running';
    case 'starting':
    case 'queued':
    case 'backoff':
      return 'starting';
    case 'failed':
    case 'unavailable':
    case 'waiting_for_device':
      return 'failed';
    default:
      return 'idle';
  }
}

/** Whether a search matches a worker: its id, stream, source, devices, decoder and renditions. */
export function searchMatches(
  r: WorkerRow & { source?: string; decoder?: string | null; renditions?: { id: string; encoder?: string | null }[] },
  query: string,
): boolean {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return true;
  const hay = [r.id, r.stream ?? '', r.source ?? '', ...devicesOf(r), r.decoder ?? '', ...(r.renditions ?? []).flatMap((x) => [x.id, x.encoder ?? ''])]
    .join(' ')
    .toLowerCase();
  return words.every((w) => hay.includes(w));
}

// ---- the rows of the list ----------------------------------------------------------------------

/** One row of the Transcoded streams list: a live worker, or an entry of the draft not stored yet. */
export interface TcRow {
  id: string;
  kind?: 'standalone' | 'inline';
  stream?: string | null;
  device?: string | null;
  split_device?: string | null;
  source: string;
  decoder?: string | null;
  renditions?: { id: string; encoder?: string | null }[];
  status?: TcStatus;
  state: TranscoderState | 'unsaved';
}

/** The live workers as rows, then the unsaved entries of the draft that have no status yet. */
export function buildRows(list: TcStatus[], unsaved: { id: string; source?: string }[]): TcRow[] {
  const out: TcRow[] = list.map((t) => ({
    id: t.id,
    kind: t.kind,
    stream: t.stream,
    device: t.device,
    split_device: t.split_device,
    source: t.source,
    decoder: t.decoder,
    renditions: t.renditions,
    status: t,
    state: t.state,
  }));
  for (const u of unsaved) if (!out.some((r) => r.id === u.id)) out.push({ id: u.id, source: u.source ?? '', state: 'unsaved' });
  return out;
}
