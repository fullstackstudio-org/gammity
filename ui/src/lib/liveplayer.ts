// The arithmetic of the live player on the stream Overview: which address it plays, the audio
// choices it offers and the address of one choice. Pure functions, unit tested
// (test/liveplayer.test.ts).

import type { MediaTrack } from './api-types';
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

/**
 * What the player tries, in order: every HLS output, then every HTTP-TS output, each first on
 * the origin of the dashboard (the same listener, with the session cookie; the dev server proxies
 * it) and then on the address of the play listener when that is another one. Outputs with DRM
 * or encryption are left out.
 */
export function playSources(urls: PlayUrl[], outputs: OutputCfg[], origin: string): PlaySource[] {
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
