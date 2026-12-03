// How one track of an inline transcode is described and edited in plain words: the one-line
// summary of a video or audio track ("H.264 · 1280×720 · 2.8 Mbit/s"), the picture-size presets of
// the track editor and the rendition id that follows the size. Pure functions on plain config
// objects, no imports of components.

type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

export const VIDEO_CODECS: Record<string, string> = { h264: 'H.264', hevc: 'H.265', mpeg2: 'MPEG-2', av1: 'AV1' };
export const AUDIO_CODECS: Record<string, string> = {
  aac: 'AAC',
  mp2: 'MP2',
  opus: 'Opus',
  ac3: 'AC-3',
  eac3: 'E-AC-3',
  alaw: 'G.711 A-law',
  mulaw: 'G.711 mu-law',
};

/** `2800` as `2.8 Mbit/s`, `128` as `128 kbit/s`. */
export function rateText(kbps: number | null | undefined): string {
  if (typeof kbps !== 'number' || !Number.isFinite(kbps)) return '';
  return kbps >= 1000 ? `${+(kbps / 1000).toFixed(2)} Mbit/s` : `${kbps} kbit/s`;
}

export interface SizePreset {
  key: string;
  label: string;
  width?: number;
  height?: number;
}

/** The picture sizes the editor offers; `source` and `custom` have no fixed size. */
export const SIZES: SizePreset[] = [
  { key: '1080p', label: '1080p (1920×1080)', width: 1920, height: 1080 },
  { key: '720p', label: '720p (1280×720)', width: 1280, height: 720 },
  { key: '576p', label: '576p (1024×576)', width: 1024, height: 576 },
  { key: '480p', label: '480p (854×480)', width: 854, height: 480 },
  { key: 'source', label: 'Same as source' },
  { key: 'custom', label: 'Custom' },
];

/** Which size choice a video setup is on: a preset, the source size or a custom size. */
export function sizeKey(video: Obj | null | undefined): string {
  const w = video?.width;
  const h = video?.height;
  if (w == null && h == null) return 'source';
  const hit = SIZES.find((p) => p.height === h && (w == null || p.width === w));
  return hit?.key ?? 'custom';
}

/** Puts a size choice into a video setup (`custom` keeps a size that is there, else starts at 720p). */
export function applySize(video: Obj, key: string): void {
  if (key === 'source') {
    delete video.width;
    delete video.height;
    return;
  }
  const p = SIZES.find((x) => x.key === key);
  if (p?.width && p.height) {
    video.width = p.width;
    video.height = p.height;
    return;
  }
  if (video.width == null && video.height == null) {
    video.width = 1280;
    video.height = 720;
  }
}

/**
 * The id a rendition gets from what it is: its picture height (`720p`), the codec for an encode at
 * the source size (`h264`) and `copy` for a copied video. Never `source`, `transcode` or `all`:
 * those name other parts of the stream and the server refuses them.
 */
export function autoId(video: Obj | string | null | undefined): string {
  if (video == null || typeof video === 'string') return 'copy';
  if (typeof video.height === 'number') return `${video.height}p`;
  return typeof video.codec === 'string' && /^[a-z0-9]+$/.test(video.codec) ? video.codec : 'video';
}

/** The picture of a video setup in words: `1280×720`, `720p` or `source size`. */
export function sizeText(video: Obj): string {
  if (video.width && video.height) return `${video.width}×${video.height}`;
  return video.height ? `${video.height}p` : 'source size';
}

/** The encode summary of a video track, `null` when the video is copied. */
export function videoOutput(r: Obj): string | null {
  const v = r.video;
  if (v === 'copy' || v == null) return null;
  const rate = v.bitrate_kbps ? rateText(v.bitrate_kbps) : v.crf != null ? `CRF ${v.crf}` : '';
  return [VIDEO_CODECS[String(v.codec ?? 'h264')] ?? String(v.codec).toUpperCase(), sizeText(v), rate].filter(Boolean).join(' · ');
}

const CHANNELS: Record<number, string> = { 1: 'mono', 2: 'stereo', 6: '5.1', 8: '7.1' };

/** The encode summary of an audio setup (its own, else the default), `null` when it copies. */
export function audioOutput(a: Obj | undefined, fallback?: Obj): string | null {
  const p = a ?? fallback ?? {};
  if (p.codec === 'copy') return null;
  const ch = p.channels ? (CHANNELS[p.channels] ?? `${p.channels} ch`) : p.layout ? String(p.layout) : '';
  return [AUDIO_CODECS[String(p.codec ?? 'aac')] ?? String(p.codec).toUpperCase(), ch, rateText(p.bitrate_kbps ?? 128)].filter(Boolean).join(' · ');
}

const ORDINAL = ['th', 'st', 'nd', 'rd'];
export function ordinal(n: number): string {
  const v = n % 100;
  return `${n}${ORDINAL[(v - 20) % 10] ?? ORDINAL[v] ?? ORDINAL[0]}`;
}

/** Where an audio track comes from, in words. */
export function audioSource(t: Obj): string {
  if (t.pid != null) return `PID ${t.pid}`;
  const parts: string[] = [];
  if (t.index != null) parts.push(`${ordinal(Number(t.index) + 1)} audio track`);
  if (t.language) parts.push(String(t.language));
  return parts.length > 0 ? parts.join(' · ') : 'Any audio track';
}

// ---- codec-specific settings ---------------------------------------------------------------------
// The sets below are the ones the server accepts (`validate/transcode.rs`: H264_PROFILES and so on).

export const PROFILES: Record<string, string[]> = {
  h264: ['baseline', 'main', 'high', 'high10'],
  hevc: ['main', 'main10'],
  mpeg2: ['simple', 'main'],
  av1: ['main'],
};
export const LEVELS: Record<string, string[]> = {
  h264: ['1', '1b', '1.1', '1.2', '1.3', '2', '2.1', '2.2', '3', '3.1', '3.2', '4', '4.1', '4.2', '5', '5.1', '5.2', '6', '6.1', '6.2'],
  hevc: ['1', '2', '2.1', '3', '3.1', '4', '4.1', '5', '5.1', '5.2', '6', '6.1', '6.2'],
  mpeg2: ['low', 'main', 'high1440', 'high'],
  av1: ['2.0', '2.1', '3.0', '3.1', '4.0', '4.1', '5.0', '5.1', '5.2', '5.3', '6.0', '6.1', '6.2', '6.3'],
};
export const PRESETS: string[] = [
  'ultrafast', 'superfast', 'veryfast', 'faster', 'fast', 'medium', 'slow', 'slower', 'veryslow', 'placebo',
  'p1', 'p2', 'p3', 'p4', 'p5', 'p6', 'p7',
];
/** The presets of a codec: the named ones, and the numbers 0 to 13 for AV1. */
export const presetsOf = (codec: string): string[] => (codec === 'av1' ? [...PRESETS, ...Array.from({ length: 14 }, (_, i) => String(i))] : PRESETS);

const TEN_BIT = ['yuv420p10le', 'yuv422p10le', 'p010le', 'p010'];

/**
 * Switches a video setup to another codec and drops what the new codec does not accept: a profile,
 * level or preset of the old codec, settings the new one has no use for (B-frames and interlacing
 * for AV1, references for MPEG-2 and AV1, a constant-quality mode for MPEG-2) and the private
 * encoder options and extra arguments, which belong to one encoder family.
 */
export function retargetCodec(video: Obj, codec: string): void {
  const before = video.codec;
  video.codec = codec;
  if (video.profile != null && !(PROFILES[codec] ?? []).includes(video.profile)) delete video.profile;
  if (video.level != null && !(LEVELS[codec] ?? []).includes(video.level)) delete video.level;
  if (video.preset != null && !presetsOf(codec).includes(String(video.preset))) delete video.preset;
  if (codec === 'av1') {
    delete video.b_frames;
    delete video.interlace;
  }
  if (codec === 'av1' || codec === 'mpeg2') delete video.refs;
  if (video.interlace === 'mbaff' && codec !== 'h264') delete video.interlace;
  if (codec === 'mpeg2') {
    delete video.crf;
    if (video.rc === 'crf') video.rc = 'vbr';
    if (typeof video.pix_fmt === 'string' && TEN_BIT.includes(video.pix_fmt)) delete video.pix_fmt;
  }
  if (typeof video.crf === 'number' && video.crf > (codec === 'av1' ? 63 : 51)) delete video.crf;
  // 10-bit output asks for the 10-bit profile of its codec; without it the pairing is refused.
  if (typeof video.pix_fmt === 'string' && TEN_BIT.includes(video.pix_fmt) && video.profile != null && video.profile !== (codec === 'hevc' ? 'main10' : 'high10')) delete video.profile;
  if (before !== codec) {
    delete video.encoder_options;
    delete video.extra_args;
  }
  ensureRate(video);
}

/** A sensible bit rate for a picture height, in kbit/s (the source size counts as 720p). */
export function defaultRateKbps(height: number | null | undefined, sourceKbps?: number | null): number {
  if (height == null) return sourceKbps && sourceKbps > 0 ? Math.min(20000, Math.max(1000, Math.round(sourceKbps))) : 3500;
  if (height >= 1080) return 6000;
  if (height >= 720) return 3500;
  if (height >= 576) return 2500;
  if (height >= 480) return 1500;
  return 800;
}

/** The rate control a video setup runs with: the explicit one, else vbr with a bit rate and crf without. */
export const effectiveRc = (video: Obj): string => String(video.rc ?? (video.bitrate_kbps != null ? 'vbr' : 'crf'));

/** Whether the bit rate is required: every rate control but constant quality needs one. */
export const rateRequired = (video: Obj): boolean => effectiveRc(video) !== 'crf' || video.codec === 'mpeg2';

/** Makes the bit rate agree with the rate control: filled when it is required, absent for crf. */
export function ensureRate(video: Obj, sourceKbps?: number | null): void {
  if (rateRequired(video)) {
    if (video.bitrate_kbps == null) video.bitrate_kbps = defaultRateKbps(video.height, sourceKbps);
  } else if (video.bitrate_kbps != null) {
    delete video.bitrate_kbps;
  }
}
