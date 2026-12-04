// The "Create ladder" helper: from a source stream and a set of presets it builds a transcoder,
// one stream per rendition (each with a `transcode` input) and the HLS and DASH outputs, with the
// highest rendition listing the others as `variants` (docs/transcoding.md, "Adaptive bitrate").
// Pure functions on plain config objects; the page puts the result into its edit session, so the
// review dialog shows it before anything is written.

import { uniqueId } from '../ids.ts';

type Obj = Record<string, unknown>;

export interface Preset {
  /** Rendition id and label. */
  key: string;
  label: string;
  width: number;
  height: number;
  bitrate_kbps: number;
  audio_kbps: number;
  profile: string;
}

/**
 * The presets, high to low. Both sizes are set with `resize: fit` (a picture of another aspect
 * ratio is letterboxed): burn-ins and logos need the full size, and so does a stable ladder.
 */
export const PRESETS: Preset[] = [
  { key: '1080p', label: '1080p', width: 1920, height: 1080, bitrate_kbps: 5000, audio_kbps: 128, profile: 'high' },
  { key: '720p', label: '720p', width: 1280, height: 720, bitrate_kbps: 2800, audio_kbps: 128, profile: 'high' },
  { key: '480p', label: '480p', width: 854, height: 480, bitrate_kbps: 1400, audio_kbps: 96, profile: 'main' },
  { key: '360p', label: '360p', width: 640, height: 360, bitrate_kbps: 800, audio_kbps: 64, profile: 'main' },
];

export interface LadderOptions {
  /** Source stream ids; one ladder is made for each. */
  sources: string[];
  /** Preset keys to include. Ignored when `profile` is set. */
  presets: string[];
  /** Use the renditions of this profile instead of the presets. */
  profile?: string | null;
  codec: 'h264' | 'hevc' | 'av1';
  hw: 'auto' | 'none' | 'nvenc' | 'qsv' | 'vaapi' | 'amf';
  /** Keyframe interval in seconds (also the base of the segment alignment). */
  gop_s: number;
  hls: boolean;
  dash: boolean;
  /** Edited bit rates (kbit/s) by preset key; they replace the preset's rate (also after the HEVC saving). */
  bitrates?: Record<string, number>;
}

export interface LadderPlan {
  transcoders: Obj[];
  streams: Obj[];
  /** One line per created object, for the preview. */
  summary: string[];
}

const slug = (s: string) => s.toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^-+|-+$/g, '') || 'x';

/** A rendition of a preset. */
export function renditionOf(p: Preset, opts: Pick<LadderOptions, 'codec'>): Obj {
  // HEVC needs about 60% of the H.264 bitrate for the same picture, AV1 about half.
  const factor = { h264: 1, hevc: 0.6, av1: 0.5 }[opts.codec] ?? 1;
  const bitrate = Math.round(p.bitrate_kbps * factor);
  const video: Obj = {
    codec: opts.codec,
    width: p.width,
    height: p.height,
    resize: 'fit',
    rc: 'vbr',
    bitrate_kbps: bitrate,
    max_bitrate_kbps: Math.round(bitrate * 1.5),
  };
  if (opts.codec === 'h264') video.profile = p.profile;
  return { id: p.key, video, audio: { codec: 'aac', bitrate_kbps: p.audio_kbps } };
}

/** A rendition with its video bit rate replaced (and the maximum kept at 1.5 times it); unchanged when `kbps` is not a positive number. */
export function withRate(r: Obj, kbps: number | undefined): Obj {
  if (!kbps || !(kbps > 0) || !r.video || typeof r.video !== 'object') return r;
  const rate = Math.round(kbps);
  return { ...r, video: { ...(r.video as Obj), bitrate_kbps: rate, max_bitrate_kbps: Math.round(rate * 1.5) } };
}

/** The renditions of a profile, as (id, height) for ordering and naming. */
function profileRenditions(profiles: Obj[], id: string): Obj[] {
  const p = profiles.find((x) => x.id === id);
  return Array.isArray(p?.renditions) ? (p.renditions as Obj[]) : [];
}

function heightOf(r: Obj): number {
  const v = r.video;
  if (v && typeof v === 'object') return Number((v as Obj).height ?? 0);
  return 0;
}

/**
 * Builds the transcoders and streams of the ladders. `streams` is the stream list the ladders
 * are added to and `transcoders` the transcoders: ids are made free against both. Nothing is
 * changed in the arguments.
 */
export function buildLadders(opts: LadderOptions, streams: Obj[], transcoders: Obj[], profiles: Obj[]): LadderPlan {
  const plan: LadderPlan = { transcoders: [], streams: [], summary: [] };
  const streamIds = new Set(streams.map((s) => String(s.id)));
  const tcIds = new Set(transcoders.map((t) => String(t.id)));
  const chosen = PRESETS.filter((p) => opts.presets.includes(p.key));

  for (const src of opts.sources) {
    const source = streams.find((s) => s.id === src);
    const srcName = typeof source?.name === 'string' && source.name !== '' ? source.name : src;
    const tcId = uniqueId(slug(src), tcIds);
    tcIds.add(tcId);

    const usesProfile = !!opts.profile;
    let renditions: Obj[];
    let labels: Map<string, string>;
    if (usesProfile) {
      renditions = profileRenditions(profiles, opts.profile as string)
        .slice()
        .sort((a, b) => heightOf(b) - heightOf(a));
      labels = new Map(renditions.map((r) => [String(r.id), String(r.id)]));
    } else {
      renditions = chosen.map((p) => withRate(renditionOf(p, opts), opts.bitrates?.[p.key]));
      labels = new Map(chosen.map((p) => [p.key, p.label]));
    }
    if (renditions.length === 0) continue;

    const tc: Obj = { id: tcId, source: src };
    if (usesProfile) tc.profile = opts.profile;
    else {
      tc.hw = opts.hw;
      tc.gop_s = opts.gop_s;
      tc.renditions = renditions;
    }
    if (usesProfile && opts.hw !== 'auto') tc.hw = opts.hw;
    plan.transcoders.push(tc);
    plan.summary.push(`Transcoder ${tcId} reads stream ${src}`);

    // Ids of the rendition streams, high to low (the first is the ladder entry point).
    const ids: string[] = [];
    for (const r of renditions) {
      const id = uniqueId(slug(`${src}_${String(r.id)}`), streamIds);
      streamIds.add(id);
      ids.push(id);
    }
    renditions.forEach((r, i) => {
      const members = i === 0 ? ids.slice(1) : [];
      const outputs: Obj[] = [];
      // AV1 plays from fMP4 segments only (players do not read AV1 in TS).
      const container = opts.codec === 'av1' ? { container: 'fmp4' } : {};
      if (opts.hls) outputs.push({ type: 'hls', id: 'hls', ...container, ...(members.length > 0 ? { variants: members } : {}) });
      if (opts.dash) outputs.push({ type: 'dash', id: 'dash', ...(members.length > 0 ? { variants: members } : {}) });
      plan.streams.push({
        id: ids[i],
        name: `${srcName} ${labels.get(String(r.id)) ?? String(r.id)}`,
        inputs: [{ type: 'transcode', id: 't', transcoder: tcId, rendition: String(r.id) }],
        outputs,
      });
      plan.summary.push(
        `Stream ${ids[i]} (${labels.get(String(r.id)) ?? String(r.id)})${members.length > 0 ? `, ladder entry with ${members.length} variants` : ''}`,
      );
    });
  }
  return plan;
}

/** Whether a ladder makes sense: a source, at least one rendition and an output type. */
export function ladderProblem(opts: LadderOptions, profiles: Obj[]): string | null {
  if (opts.sources.length === 0) return 'Pick at least one source stream.';
  if (opts.profile) {
    if (profileRenditions(profiles, opts.profile).length === 0) return 'This profile has no renditions.';
  } else if (opts.presets.length === 0) return 'Pick at least one rendition.';
  if (!opts.hls && !opts.dash) return 'Pick HLS, DASH or both.';
  return null;
}
