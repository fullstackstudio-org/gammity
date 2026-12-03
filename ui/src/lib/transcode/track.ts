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
