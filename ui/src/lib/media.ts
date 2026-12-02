// The media library, pure parts: how the dashboard reads the files of the library, matches the
// path of an input to a file, words the "used by" lines and sorts out which dropped files can be
// sent. No Svelte imports: the unit tests load this file too (`npm run test:unit`).

import type { MediaFile, MediaKind } from './api-types.ts';

/** What an input points to: the `path` of an `image` or a looping `file` input. */
export type FallbackMode = 'none' | 'picture' | 'video';

/** The library file whose stored path is `path`, if any. */
export function findByPath(items: MediaFile[], path: unknown): MediaFile | undefined {
  if (typeof path !== 'string' || path === '') return undefined;
  return items.find((m) => m.path === path);
}

/** `used by 3 streams`, `not used`. */
export function usedText(file: Pick<MediaFile, 'used_by'>): string {
  const streams = new Set(file.used_by.map((u) => u.stream));
  if (streams.size === 0) return 'Not used';
  return `Used by ${streams.size} ${streams.size === 1 ? 'stream' : 'streams'}`;
}

/** The distinct streams that use a file, in order. */
export function usedStreams(file: Pick<MediaFile, 'used_by'>): string[] {
  return [...new Set(file.used_by.map((u) => u.stream))];
}

/** `1920 x 1080`, `1:02` for a video, joined with the size. */
export function detailText(file: MediaFile, size: (n: number) => string): string {
  const parts: string[] = [];
  if (file.width && file.height) parts.push(`${file.width}×${file.height}`);
  if (file.duration_s != null && file.duration_s > 0) parts.push(clockOf(file.duration_s));
  parts.push(size(file.size_bytes));
  return parts.join(' · ');
}

/** 62.4 seconds as `1:02`. */
export function clockOf(seconds: number): string {
  const s = Math.round(seconds);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

export interface PickedFiles {
  accepted: File[];
  /** The files that are not sent, with the reason. */
  refused: { name: string; reason: string }[];
}

const PICTURE = /\.(png|jpe?g)$/i;
const VIDEO = /\.(ts|mp4)$/i;

/**
 * Splits dropped files before anything is sent: by extension (the server looks at the content
 * anyway) and, when the picker wants one kind, by that kind.
 */
export function pickFiles(files: File[], kind: MediaKind | undefined, limits: { picture: number; video: number }): PickedFiles {
  const out: PickedFiles = { accepted: [], refused: [] };
  for (const f of files) {
    const picture = PICTURE.test(f.name);
    const video = VIDEO.test(f.name);
    if (!picture && !video) {
      out.refused.push({ name: f.name, reason: 'not a PNG, JPEG, TS or MP4 file' });
    } else if (kind === 'picture' && !picture) {
      out.refused.push({ name: f.name, reason: 'this fallback needs a picture (PNG or JPEG)' });
    } else if (kind === 'video' && !video) {
      out.refused.push({ name: f.name, reason: 'this fallback needs a video (TS or MP4)' });
    } else if (f.size > (picture ? limits.picture : limits.video)) {
      out.refused.push({ name: f.name, reason: `larger than the ${picture ? 'picture' : 'video'} limit` });
    } else {
      out.accepted.push(f);
    }
  }
  return out;
}

/** The `accept` attribute of the file input. */
export function acceptOf(kind: MediaKind | undefined): string {
  const picture = 'image/png,image/jpeg,.png,.jpg,.jpeg';
  const video = 'video/mp4,video/mp2t,.ts,.mp4';
  return kind === 'picture' ? picture : kind === 'video' ? video : `${picture},${video}`;
}
