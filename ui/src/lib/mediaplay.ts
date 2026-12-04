// Playing a library video in the dashboard: whether this browser decodes it, the recipe of the
// "browser preview" variant that fixes it when it does not, and the address the player reads.
// Pure functions, unit tested (test/mediaplay.test.ts). No Svelte imports.

import type { MediaFile } from './api-types.ts';
import { codecWord, type CodecSupport } from './liveplayer.ts';
import { suggestedBitrate, sameRecipe } from './mediavariants.ts';
import type { Recipe } from './media.ts';

/** What a browser can do with a video of the library. */
export type Playability =
  /** Its codecs are not known (no ffmpeg at upload time): try it. */
  | { state: 'unknown' }
  /** The browser decodes the video and the sound. */
  | { state: 'ok' }
  /** The video plays, but the browser cannot decode the sound. */
  | { state: 'silent'; note: string }
  /** The browser cannot decode the video: nothing but black would show. */
  | { state: 'blocked'; note: string };

type Codecs = Pick<MediaFile, 'video_codec' | 'audio_codec'>;

/** Whether `can` decodes the codecs of a stored video. */
export function playability(file: Codecs, can: CodecSupport): Playability {
  const video = file.video_codec;
  if (!video) return { state: 'unknown' };
  if (!can(video)) {
    return { state: 'blocked', note: `This browser cannot play ${codecWord(video, 'video')}.` };
  }
  const audio = file.audio_codec;
  if (audio && !can(audio)) {
    return { state: 'silent', note: `This browser cannot play ${codecWord(audio, 'audio')}: the video plays without sound.` };
  }
  return { state: 'ok' };
}

/** Whether the preview is worth offering: the video or the sound will not play as it is. */
export const needsPreview = (p: Playability): boolean => p.state === 'blocked' || p.state === 'silent';

/**
 * The recipe of the "browser preview" of a video: H.264 + AAC, which every browser plays, at 480p
 * at most so it is small and quick to make. When the video itself is playable and only the sound
 * is not, the video is copied and only the sound is encoded, which takes seconds.
 */
export function previewRecipe(file: Pick<MediaFile, 'video_codec' | 'height'>, can: CodecSupport): Recipe {
  if (file.video_codec && can(file.video_codec)) return { kind: 'video', video: 'copy', audio: 'aac' };
  const big = (file.height ?? 0) > 480;
  return {
    kind: 'video',
    video: 'h264',
    audio: 'aac',
    ...(big ? { height: 480 } : {}),
    video_bitrate_kbps: suggestedBitrate(big ? 480 : (file.height ?? undefined)),
  };
}

/** The variant that already is this preview (made, or being made), if any. */
export function existingPreview(variants: MediaFile[], recipe: Recipe): MediaFile | undefined {
  return variants.find((v) => v.status !== 'failed' && v.recipe && sameRecipe(v.recipe, recipe));
}

/**
 * The variant to play instead of the original: the first one that is ready and that the browser
 * decodes completely (its codecs are known). The newest first, as the server lists them.
 */
export function playableVariant(variants: MediaFile[], can: CodecSupport): MediaFile | undefined {
  return variants.find((v) => v.kind === 'video' && (v.status ?? 'ready') === 'ready' && v.video_codec !== undefined && playability(v, can).state === 'ok');
}

/** The address of the bytes of a file for the player (`GET /media/{id}/play`, with byte ranges). */
export const playUrl = (item: Pick<MediaFile, 'id'>): string => `/api/v1/media/${encodeURIComponent(item.id)}/play`;

/**
 * The player's source description for mpegts.js: a plain file (not live) with its length when
 * known, so the controls show it.
 */
export function playerSource(item: Pick<MediaFile, 'id' | 'duration_s'>, url: string): { type: 'mpegts'; isLive: false; url: string; duration?: number } {
  const d = item.duration_s;
  return { type: 'mpegts', isLive: false, url, ...(d && d > 0 ? { duration: Math.round(d * 1000) } : {}) };
}
