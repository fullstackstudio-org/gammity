// Words for the media info of a stream (`GET /streams/{id}/media`): the track lines of the
// Input and Output panels, the quality badge of the header and the selectors an operator can
// copy. Pure functions, so they are unit tested (test/mediainfo.test.ts).

import type { MediaRendition, MediaTrack, MediaTrackKind, PidRow } from './api-types';

/** Short codec names as a person writes them. */
const CODECS: Record<string, string> = {
  h264: 'h264',
  hevc: 'hevc',
  mpeg2video: 'mpeg2 video',
  mpeg1video: 'mpeg1 video',
  mpeg4: 'mpeg4 video',
  aac: 'aac',
  ac3: 'ac3',
  eac3: 'eac3',
  dts: 'dts',
  opus: 'opus',
  mp1: 'mp1',
  mp2: 'mp2',
  mp3: 'mp3',
  subtitle: 'subtitle',
  teletext: 'teletext',
};

export function codecName(codec: string): string {
  return CODECS[codec] ?? codec;
}

/** The kinds in the order the panels list them, with the word of the legend. */
export const KIND_WORD: Record<MediaTrackKind, string> = {
  video: 'Video',
  audio: 'Audio',
  subtitle: 'Subtitles',
  teletext: 'Teletext',
};

/** `mono`, `stereo`, `5.1`; other layouts by their number of channels. */
export function channelName(channels: number): string {
  switch (channels) {
    case 1:
      return 'mono';
    case 2:
      return 'stereo';
    case 6:
      return '5.1';
    case 8:
      return '7.1';
    default:
      return `${channels} ch`;
  }
}

/** `25`, `29.97`, `59.94`: two decimals only where they are there. */
export function fpsText(fps: number): string {
  return String(Math.round(fps * 100) / 100);
}

/** A bit rate in kbit/s, like a track line shows it: `128 kbit/s`. */
export function kbit(bps: number): string {
  return `${Math.round(bps / 1000).toLocaleString('en-GB')} kbit/s`;
}

/** The size of a picture, `1024x576`. */
export function sizeText(t: Pick<MediaTrack, 'width' | 'height'>): string | null {
  return t.width && t.height ? `${t.width}x${t.height}` : null;
}

/** `progressive`, `interlaced`, or nothing when the stream does not tell. */
export function scanText(progressive: boolean | null | undefined): string | null {
  if (progressive === true) return 'progressive';
  if (progressive === false) return 'interlaced';
  return null;
}

/**
 * The facts of one track line, in reading order, only those that are known:
 * video `mpeg2 video`, `1024x576`, `25 fps`, `interlaced`; audio `ac3`, `stereo`, `48 kHz`, `fra`;
 * a subtitle `subtitle`, `fra`. The id, the bit rate and the PIDs are shown beside them.
 */
export function trackFacts(t: MediaTrack): string[] {
  const facts = [codecName(t.codec)];
  if (t.kind === 'video') {
    const size = sizeText(t);
    if (size) facts.push(size);
    if (t.fps) facts.push(`${fpsText(t.fps)} fps`);
    const scan = scanText(t.progressive);
    if (scan) facts.push(scan);
  } else if (t.kind === 'audio') {
    if (t.channels) facts.push(channelName(t.channels));
    if (t.sample_rate) facts.push(`${fpsText(t.sample_rate / 1000)} kHz`);
  }
  if (t.language) facts.push(t.language);
  return facts;
}

/** The whole line as text (for the accessible name and tests): `a1 ac3 stereo 48 kHz fra, 128 kbit/s, pid 2672`. */
export function trackLine(t: MediaTrack): string {
  const bitrate = t.bitrate_bps > 0 ? `, ${kbit(t.bitrate_bps)}` : '';
  const pid = t.source_pid !== undefined && t.source_pid !== null ? `pid ${t.pid} (was ${t.source_pid})` : `pid ${t.pid}`;
  return `${t.id} ${trackFacts(t).join(' ')}${bitrate}, ${pid}`;
}

/** The selector of a track for `?tracks=`. */
export function trackSelector(t: Pick<MediaTrack, 'id'>): string {
  return `?tracks=${t.id}`;
}

/** The selector in the stream id of an SRT caller (the access control syntax of docs/track-selection.md). */
export function srtStreamId(stream: string, t: Pick<MediaTrack, 'id'>): string {
  return `#!::r=${stream},tracks=${t.id}`;
}

/** The compact line of a rendition: `sd 640x360 800 kbit/s`. */
export function renditionLine(r: MediaRendition): string {
  const parts: string[] = [r.id];
  const size = r.video ? sizeText(r.video) : null;
  if (size) parts.push(size);
  const rate = r.video && r.video.bitrate_bps > 0 ? r.video.bitrate_bps : r.bitrate_bps;
  if (rate > 0) parts.push(kbit(rate));
  return parts.join(' ');
}

export type QualityClass = 'SD' | 'HD' | 'FHD' | 'UHD';

/**
 * The class of a picture by its height: UHD from 2160 lines, FHD from 1080, HD from 720, below
 * that SD. `null` while the height is not known. A 1920x800 film crop is FHD (the width counts
 * as well), as is a 1440x1080 anamorphic picture.
 */
export function qualityClass(width: number | null | undefined, height: number | null | undefined): QualityClass | null {
  if (!height) return null;
  if (height >= 2160 || (width ?? 0) >= 3840) return 'UHD';
  if (height >= 1080 || (width ?? 0) >= 1920) return 'FHD';
  if (height >= 720 || (width ?? 0) >= 1280) return 'HD';
  return 'SD';
}

/** The first video track of a side, if it has one. */
export function firstVideo(tracks: MediaTrack[]): MediaTrack | undefined {
  return tracks.find((t) => t.kind === 'video');
}

/** The depth of an archive in the words of a person: `1 month`, `3 days`, `5 hours`, `12 min`. */
export function depthWords(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? '' : 's'}`;
  if (s >= 30 * 86400) return plural(Math.floor(s / (30 * 86400)), 'month');
  if (s >= 86400) return plural(Math.floor(s / 86400), 'day');
  if (s >= 3600) return plural(Math.floor(s / 3600), 'hour');
  return `${Math.floor(s / 60)} min`;
}

/** A data PID beside the tracks: SCTE-35 cues, EIT, other private data. */
export interface DataPid {
  pid: number;
  /** What it carries, as the analyzer names it (`SCTE-35`, `EIT`). */
  name: string;
  bitrate_bps: number;
}

/**
 * The data PIDs of an analyzed transport stream that belong in the media info: the PIDs of kind
 * `data` (SCTE-35, private data) and the EIT, the programme guide the stream carries. The other
 * tables (PAT, PMT, SDT, NIT) and padding are left to the Analysis tab.
 */
export function dataPids(pids: Pick<PidRow, 'pid' | 'kind' | 'label' | 'bitrate_bps'>[]): DataPid[] {
  return pids
    .filter((p) => p.kind === 'data' || (p.kind === 'psi' && /^EIT\b/.test(p.label)))
    .map((p) => ({ pid: p.pid, name: p.label, bitrate_bps: p.bitrate_bps }));
}

// --- The media table of the stream Overview: one row per track, input and output side by side. ---

/** Bibliographic ISO 639-2 codes and a few common ones that Intl may not know, with their names. */
const LANGUAGES: Record<string, string> = {
  ger: 'German',
  fre: 'French',
  dut: 'Dutch',
  spa: 'Spanish',
  ita: 'Italian',
  por: 'Portuguese',
  eng: 'English',
  deu: 'German',
  fra: 'French',
  nld: 'Dutch',
  nor: 'Norwegian',
  swe: 'Swedish',
  dan: 'Danish',
  fin: 'Finnish',
  pol: 'Polish',
  tur: 'Turkish',
  rus: 'Russian',
  ara: 'Arabic',
  und: 'Undetermined',
  qaa: 'Original',
};

let displayNames: Intl.DisplayNames | null | undefined;

/** `German (deu)` for a known ISO 639-2 code, the bare code for an unknown one. */
export function languageName(code: string | null | undefined): string {
  if (!code) return '';
  const known = LANGUAGES[code.toLowerCase()];
  if (known) return `${known} (${code})`;
  try {
    displayNames ??= new Intl.DisplayNames(['en'], { type: 'language' });
    const name = displayNames.of(code);
    if (name && name.toLowerCase() !== code.toLowerCase()) return `${name} (${code})`;
  } catch {
    // An unknown or malformed code: show it as it is.
  }
  return code;
}

/** A bit rate as a bare figure in kbit/s (the table header carries the unit): `3,948`. */
export function kbitFigure(bps: number): string {
  return Math.round(bps / 1000).toLocaleString('en-GB');
}

/** The picture format of a video track: `1280×720 · 25p`, `1024×576 · 25i`, `25 fps` when the scan is unknown. */
function videoFormat(t: MediaTrack): string {
  const parts: string[] = [];
  if (t.width && t.height) parts.push(`${t.width}×${t.height}`);
  if (t.fps) {
    const scan = t.progressive === true ? 'p' : t.progressive === false ? 'i' : null;
    parts.push(scan ? `${fpsText(t.fps)}${scan}` : `${fpsText(t.fps)} fps`);
  }
  return parts.join(' · ');
}

/** The format of a track: `1280×720 · 25p` for video, `Stereo · 48 kHz` for audio, empty otherwise. */
export function formatText(t: MediaTrack): string {
  if (t.kind === 'video') return videoFormat(t);
  if (t.kind === 'audio') {
    const parts: string[] = [];
    if (t.channels) {
      const name = channelName(t.channels);
      parts.push(name.charAt(0).toUpperCase() + name.slice(1));
    }
    if (t.sample_rate) parts.push(`${fpsText(t.sample_rate / 1000)} kHz`);
    return parts.join(' · ');
  }
  return '';
}

/** `Video`, `Audio 1`, `Subtitles`: the kind, numbered only where the kind occurs more than once on its side. */
export function trackWord(t: MediaTrack, side: MediaTrack[]): string {
  const same = side.filter((x) => x.kind === t.kind);
  const word = KIND_WORD[t.kind];
  return same.length > 1 ? `${word} ${same.indexOf(t) + 1}` : word;
}
