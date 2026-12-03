// The arithmetic of the live player on the stream Overview: which address it plays, the audio
// choices it offers and the address of one choice. Pure functions, unit tested
// (test/liveplayer.test.ts).

import type { MediaTrack, StreamMedia } from './api-types';
import { channelName, codecName, languageName } from './mediainfo.ts';
import type { PlayUrl } from './playurls';

/** One address the player can try: an HLS playlist (hls.js) or an HTTP-TS stream (mpegts.js). */
export interface PlaySource {
  kind: 'hls' | 'ts';
  url: string;
}

interface OutputCfg {
  id?: unknown;
  drm?: unknown;
  encryption?: unknown;
}

/** An output the browser cannot play: DRM or HLS encryption. */
function locked(o: OutputCfg | undefined): boolean {
  return !!o && ((o.drm !== undefined && o.drm !== null) || (o.encryption !== undefined && o.encryption !== null));
}

/** Whether this browser decodes a codec of the media info (`h264`, `mpeg2video`, `mp2`). */
export type CodecSupport = (codec: string) => boolean;

/**
 * The Media Source type each codec needs, for the codecs both hls.js and mpegts.js take out of a
 * transport stream. A codec missing here (MPEG-2 and MPEG-1 video, MPEG-4 part 2, DTS) is dropped
 * by both demuxers without an error: the video stays black while the sound plays.
 */
const MSE_TYPE: Record<string, string> = {
  h264: 'video/mp4; codecs="avc1.4d401f"',
  hevc: 'video/mp4; codecs="hvc1.1.6.L93.B0"',
  aac: 'audio/mp4; codecs="mp4a.40.2"',
  mp1: 'audio/mpeg',
  mp2: 'audio/mpeg',
  mp3: 'audio/mpeg',
  ac3: 'audio/mp4; codecs="ac-3"',
  eac3: 'audio/mp4; codecs="ec-3"',
  opus: 'audio/mp4; codecs="opus"',
};

/** What a browser without Media Source Extensions (iPhone Safari, native HLS) plays. */
const NATIVE = new Set(['h264', 'hevc', 'aac', 'mp3', 'ac3', 'eac3']);

/** The codecs a browser with this `isTypeSupported` decodes; without one, what native HLS plays. */
export function codecSupport(isTypeSupported: ((type: string) => boolean) | null): CodecSupport {
  return (codec) => {
    const type = MSE_TYPE[codec];
    if (!type) return false;
    if (!isTypeSupported) return NATIVE.has(codec);
    try {
      return isTypeSupported(type);
    } catch {
      return false;
    }
  };
}

/** The codec support of this browser. */
export function browserCodecs(): CodecSupport {
  const w = globalThis as { MediaSource?: { isTypeSupported(t: string): boolean }; ManagedMediaSource?: { isTypeSupported(t: string): boolean } };
  const mse = w.MediaSource ?? w.ManagedMediaSource;
  return codecSupport(mse ? (t) => mse.isTypeSupported(t) : null);
}

/** The codecs an output sends: its video (several for an HLS ladder, empty for radio) and its audio. */
export interface OutputCodecs {
  video: string[];
  audio: string[];
}

/** An output in the stream detail: which rendition it sends (`source`, a rendition id, or none). */
interface OutputInfoLike {
  id: string;
  kind?: string;
  rendition?: string | null;
}

/**
 * The codecs of one output from the media info of the stream; `null` while they are not known
 * (the stream does not run here, or the media info has not arrived), so the player still tries it.
 * An output of a transcoded stream sends the source (`rendition: "source"`), one rendition, or,
 * without a rendition, the primary rendition (HTTP-TS) or the whole ladder (HLS).
 */
export function outputCodecs(output: string, infos: OutputInfoLike[] | undefined, media: StreamMedia | null | undefined): OutputCodecs | null {
  if (!media?.running) return null;
  const info = infos?.find((o) => o.id === output);
  const kinds = (tracks: MediaTrack[], kind: MediaTrack['kind']) => tracks.filter((t) => t.kind === kind).map((t) => t.codec);
  const out = media.output.tracks ?? [];
  const renditions = media.output.renditions ?? [];
  const audio = kinds(out, 'audio');
  if (info?.rendition === 'source') {
    const input = media.input?.tracks ?? [];
    return { video: kinds(input, 'video'), audio: kinds(input, 'audio') };
  }
  if (info?.rendition) {
    const r = renditions.find((x) => x.id === info.rendition);
    if (!r?.video) return null;
    return { video: [r.video.codec], audio };
  }
  if (info?.kind === 'hls' && renditions.length > 1) {
    const video = renditions.map((r) => r.video?.codec).filter((c): c is string => !!c);
    return { video: video.length > 0 ? video : kinds(out, 'video'), audio };
  }
  if (out.length === 0) return null;
  return { video: kinds(out, 'video'), audio };
}

/** Whether the browser shows an output: a video it decodes, or for radio audio it decodes. Unknown codecs: try it. */
export function outputPlayable(c: OutputCodecs | null, can: CodecSupport): boolean {
  if (!c) return true;
  if (c.video.length > 0) return c.video.some(can);
  return c.audio.some(can);
}

/** Codec names in a sentence: `MPEG-2 video`, `MP2 audio`. */
const CODEC_WORD: Record<string, string> = {
  h264: 'H.264',
  hevc: 'HEVC',
  mpeg2video: 'MPEG-2',
  mpeg1video: 'MPEG-1',
  mpeg4: 'MPEG-4 part 2',
  aac: 'AAC',
  ac3: 'AC-3',
  eac3: 'E-AC-3',
  dts: 'DTS',
  opus: 'Opus',
  mp1: 'MP1',
  mp2: 'MP2',
  mp3: 'MP3',
};

export function codecWord(codec: string, kind: 'video' | 'audio'): string {
  return `${CODEC_WORD[codec] ?? codec} ${kind}`;
}

/**
 * What the browser cannot decode when no output is left to play because of its codecs
 * (`MPEG-2 video / MP2 audio`), or `null` when that is not why nothing plays.
 */
export function codecBlock(
  urls: PlayUrl[],
  outputs: OutputCfg[],
  codecsOf: (output: string) => OutputCodecs | null,
  can: CodecSupport,
): string | null {
  const words: string[] = [];
  let blocked = false;
  for (const u of urls) {
    if (u.group !== 'web' || (u.protocol !== 'HLS' && u.protocol !== 'HTTP-TS') || !u.enabled) continue;
    if (locked(outputs.find((o) => o.id === u.output))) continue;
    const c = codecsOf(u.output);
    if (outputPlayable(c, can)) return null;
    blocked = true;
    const add = (w: string) => {
      if (!words.includes(w)) words.push(w);
    };
    for (const v of c?.video ?? []) if (!can(v)) add(codecWord(v, 'video'));
    for (const a of c?.audio ?? []) if (!can(a)) add(codecWord(a, 'audio'));
  }
  return blocked ? words.join(' / ') || 'this stream' : null;
}

/**
 * The audio the player starts with when the first track is one the browser cannot decode: the
 * first track it can, else no audio at all (`silent`, the picture only), so a sound the browser
 * cannot decode never stops the picture. `audio: null` keeps the stream as it is.
 */
export function startAudio(tracks: MediaTrack[], can: CodecSupport): { audio: string | null; silent: string | null } {
  const audio = tracks.filter((t) => t.kind === 'audio');
  if (audio.length === 0 || can(audio[0].codec)) return { audio: null, silent: null };
  const good = audio.find((t) => can(t.codec));
  if (good) return { audio: good.id, silent: null };
  const words = [...new Set(audio.map((t) => codecWord(t.codec, 'audio')))];
  return { audio: null, silent: words.join(' / ') };
}

/** The address of the picture alone (`?tracks=v1`), for a stream whose sound the browser cannot decode. */
export function videoOnly(url: string, tracks: MediaTrack[]): string {
  const video = tracks.filter((t) => t.kind === 'video').map((t) => t.id);
  if (video.length === 0) return url;
  const u = new URL(url, 'http://placeholder.invalid');
  u.searchParams.set('tracks', video.join(''));
  return url.startsWith('http') ? u.toString() : `${u.pathname}${u.search}`;
}

/**
 * What the player tries, in order: every HLS output, then every HTTP-TS output, each first on
 * the origin of the dashboard (the same listener, with the session cookie; the dev server proxies
 * it) and then on the address of the play listener when that is another one. Outputs with DRM
 * or encryption are left out, and so are outputs whose codecs the browser cannot decode (when
 * `codecsOf` knows them): hls.js and mpegts.js drop MPEG-2 video without an error, which leaves a
 * black picture.
 */
export function playSources(
  urls: PlayUrl[],
  outputs: OutputCfg[],
  origin: string,
  codecsOf?: (output: string) => OutputCodecs | null,
  can?: CodecSupport,
): PlaySource[] {
  const out: PlaySource[] = [];
  const add = (kind: PlaySource['kind'], url: string) => {
    if (!out.some((x) => x.url === url)) out.push({ kind, url });
  };
  for (const [protocol, kind] of [
    ['HLS', 'hls'],
    ['HTTP-TS', 'ts'],
  ] as const) {
    for (const u of urls) {
      if (u.group !== 'web' || u.protocol !== protocol || !u.enabled) continue;
      if (locked(outputs.find((o) => o.id === u.output))) continue;
      if (codecsOf && can && !outputPlayable(codecsOf(u.output), can)) continue;
      let here = u.url;
      try {
        const parsed = new URL(u.url);
        here = `${origin}${parsed.pathname}${parsed.search}`;
      } catch {
        // A relative address: it is on this origin already.
      }
      add(kind, here);
      add(kind, u.url);
    }
  }
  return out;
}

/** Why the dashboard cannot play the stream at all: `drm` when it is scrambled or every playable output is protected. */
export function protection(cfg: { scramble?: unknown; outputs?: OutputCfg[] } | undefined, sources: PlaySource[]): 'drm' | null {
  if (!cfg) return null;
  if (cfg.scramble !== undefined && cfg.scramble !== null) return 'drm';
  return sources.length === 0 && (cfg.outputs ?? []).some(locked) ? 'drm' : null;
}

export interface AudioChoice {
  /** The track id (`a2`). */
  id: string;
  /** `a2 · eng · aac stereo` */
  label: string;
}

/** One choice per audio track of the output, labelled by language, codec and channels. */
export function audioChoices(tracks: MediaTrack[]): AudioChoice[] {
  return tracks
    .filter((t) => t.kind === 'audio')
    .map((t) => {
      const parts = [t.id];
      if (t.language) parts.push(t.language);
      const how = [codecName(t.codec), t.channels ? channelName(t.channels) : ''].filter(Boolean).join(' ');
      parts.push(how);
      return { id: t.id, label: parts.join(' · ') };
    });
}

/**
 * The address that plays the video with one audio track: the play request's track selection
 * (`?tracks=v1a2`, docs/track-selection.md), which the HLS playlist keeps on every segment.
 * `audio` null plays the stream as it is.
 */
export function withAudio(url: string, tracks: MediaTrack[], audio: string | null): string {
  if (!audio) return url;
  const video = tracks.filter((t) => t.kind === 'video').map((t) => t.id);
  const u = new URL(url, 'http://placeholder.invalid');
  u.searchParams.set('tracks', [...video, audio].join(''));
  return url.startsWith('http') ? u.toString() : `${u.pathname}${u.search}`;
}

/** Seconds behind live, as the player shows it: `4 s`, `12 s`, `1 min 5 s`. */
export function latencyText(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  return s < 60 ? `${s} s` : `${Math.floor(s / 60)} min ${s % 60} s`;
}

/** A language by its name only (`Dutch`), from an ISO 639 code of either kind; the code itself when unknown. */
export function plainLanguage(code: string | null | undefined): string {
  return languageName(code).replace(/ \([^)]*\)$/, '');
}

/**
 * The audio choices of the menu, named by language (`Dutch`). When two tracks share a language the
 * codec and channels tell them apart (`English · AC-3 5.1`), and when that is not enough the track id.
 */
export function audioOptions(tracks: MediaTrack[]): AudioChoice[] {
  const audio = tracks.filter((t) => t.kind === 'audio');
  const how = (t: MediaTrack) => [codecName(t.codec), t.channels ? channelName(t.channels) : ''].filter(Boolean).join(' ');
  const named = audio.map((t) => ({ t, name: t.language ? plainLanguage(t.language) : `Track ${t.id}` }));
  const labels = named.map(({ t, name }) => {
    if (named.filter((o) => o.name === name).length < 2) return name;
    return `${name} · ${how(t)}`;
  });
  return audio.map((t, i) => ({ id: t.id, label: labels.filter((l) => l === labels[i]).length > 1 ? `${labels[i]} · ${t.id}` : labels[i] }));
}

/** The name of a language track the player found (`Dutch`): from its language code when it has one, else its own name. */
export function trackName(t: { name?: string; lang?: string }, fallback: string): string {
  if (t.lang) {
    const plain = plainLanguage(t.lang);
    if (plain && plain.toLowerCase() !== t.lang.toLowerCase()) return plain;
  }
  return t.name || t.lang || fallback;
}

/** A quality level as the menu names it: `720p`, else its bit rate (`2.4 Mbit/s`). */
export function levelText(level: { height?: number; bitrate?: number }): string {
  if (level.height) return `${level.height}p`;
  const bps = level.bitrate ?? 0;
  return bps >= 1_000_000 ? `${(bps / 1_000_000).toFixed(1)} Mbit/s` : `${Math.round(bps / 1000)} kbit/s`;
}
