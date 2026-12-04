// The media library, pure parts: how the dashboard reads the files of the library, matches the
// path of an input to a file, words the "used by" lines and sorts out which dropped files can be
// sent. No Svelte imports: the unit tests load this file too (`npm run test:unit`).

import type { MediaFile, MediaFit, MediaKind, MediaRecipe, MediaStatus } from './api-types.ts';
import { recipeSummary } from './mediavariants.ts';

// ---- Variants: the generated types, under the names the dashboard uses -----------------------

export type MediaItem = MediaFile;
/** `GET /media/{id}`: an original carries its variants as `variant_items`. */
export type MediaDetail = MediaFile;
export type Recipe = MediaRecipe;
export type PictureRecipe = Extract<MediaRecipe, { kind: 'picture' }>;
export type VideoRecipe = Extract<MediaRecipe, { kind: 'video' }>;
export type PictureToVideoRecipe = Extract<MediaRecipe, { kind: 'picture_to_video' }>;
export type VideoToPictureRecipe = Extract<MediaRecipe, { kind: 'video_to_picture' }>;
export type PictureFit = MediaFit;
export type { MediaStatus };

export const statusOf = (item: Pick<MediaFile, 'status'>): MediaStatus => item.status ?? 'ready';
export const isVariant = (item: Pick<MediaFile, 'parent'>): boolean => !!item.parent;
export const isProcessing = (item: Pick<MediaFile, 'status'>): boolean => statusOf(item) === 'processing';
export const anyProcessing = (items: Pick<MediaFile, 'status'>[]): boolean => items.some(isProcessing);

/** The originals of a flat list (the list holds the variants too). */
export function originalsOf<T extends MediaItem>(items: T[]): T[] {
  return items.filter((m) => !m.parent);
}

/** The variants of one original, oldest first. */
export function variantsOf<T extends MediaItem>(items: T[], id: string): T[] {
  return items.filter((m) => m.parent === id).sort((a, b) => a.created_ms - b.created_ms);
}

/** The original of an item (the item itself when it is one, or when the original is not in the list). */
export function rootOf<T extends MediaItem>(items: T[], item: T): T {
  return (item.parent ? items.find((m) => m.id === item.parent) : undefined) ?? item;
}

/** The URL of the stored file (`GET /media/{id}/file`). */
export const fileUrl = (item: Pick<MediaFile, 'thumbnail_url'>): string => item.thumbnail_url.replace(/\/thumbnail(\?.*)?$/, '/file');

/** What an input points to: the `path` of an `image` or a looping `file` input. */
export type FallbackMode = 'none' | 'picture' | 'video';

/** The library file whose stored path is `path`, if any. */
export function findByPath(items: MediaFile[], path: unknown): MediaFile | undefined {
  if (typeof path !== 'string' || path === '') return undefined;
  return items.find((m) => m.path === path);
}

/**
 * The display name of the library file stored at `path`, or the path itself when it is not a
 * library file (a hand-typed path, a deleted file, a library that is not loaded yet).
 */
export function libraryName(items: MediaItem[], path: string): string {
  return displayName(items, path) ?? path;
}

/**
 * What to call the file stored at `path` where it is chosen: the name of an original, and for a
 * variant the name of its original and the variant in words (`slate · JPEG 720p`). Undefined when
 * the path is not a library file.
 */
export function displayName(items: MediaItem[], path: unknown): string | undefined {
  const item = findByPath(items, path) as MediaItem | undefined;
  if (!item) return undefined;
  if (!item.parent) return item.name;
  const root = rootOf(items, item);
  return `${root.name} · ${item.recipe ? recipeSummary(item.recipe) : item.name}`;
}

/** The places that use an original or any of its variants, each with the variant that is used (empty for the original). */
export interface UseOfFamily {
  stream: string;
  input: string;
  /** The summary of the variant that is used; empty when it is the original. */
  via: string;
}
export function familyUse(item: MediaItem, variants: MediaItem[]): UseOfFamily[] {
  const own = item.used_by.map((u) => ({ stream: u.stream, input: u.input, via: '' }));
  const other = variants.flatMap((v) => v.used_by.map((u) => ({ stream: u.stream, input: u.input, via: v.recipe ? recipeSummary(v.recipe) : v.name })));
  return [...own, ...other];
}

/** The original with the use of its variants added to its own: what "Used by" and "Unused" mean for a tile. */
export function withFamilyUse(item: MediaItem, variants: MediaItem[]): MediaItem {
  if (variants.length === 0) return item;
  const seen = new Set<string>();
  const used_by = familyUse(item, variants)
    .map((u) => ({ stream: u.stream, input: u.input }))
    .filter((u) => (seen.has(`${u.stream}\n${u.input}`) ? false : (seen.add(`${u.stream}\n${u.input}`), true)));
  return { ...item, used_by };
}

/** `3 variants`, `1 variant, 1 processing`, or empty for an original without any. */
export function variantNote(variants: MediaItem[]): string {
  if (variants.length === 0) return '';
  const base = `${variants.length} ${variants.length === 1 ? 'variant' : 'variants'}`;
  const busy = variants.filter(isProcessing).length;
  return busy > 0 ? `${base}, ${busy} processing` : base;
}

/** What `MediaUse.input` says for the global fallback (`settings.failover.fallback`); its stream is empty. */
export const GLOBAL_FALLBACK = 'settings.failover.fallback';
/** What `MediaUse.input` says for the `backup.fallback` of a stream. */
export const STREAM_FALLBACK = 'backup.fallback';

/** The distinct streams that use a file, in order (the global fallback is not a stream). */
export function usedStreams(file: Pick<MediaFile, 'used_by'>): string[] {
  return [...new Set(file.used_by.map((u) => u.stream).filter((s) => s !== ''))];
}

/** Whether the file is the global fallback. */
export function usedGlobally(file: Pick<MediaFile, 'used_by'>): boolean {
  return file.used_by.some((u) => u.input === GLOBAL_FALLBACK);
}

/** `Used by 3 streams`, `Global fallback`, `Not used`. */
export function usedText(file: Pick<MediaFile, 'used_by'>): string {
  const n = usedStreams(file).length;
  const global = usedGlobally(file);
  if (n === 0) return global ? 'Global fallback' : 'Not used';
  const streams = `Used by ${n} ${n === 1 ? 'stream' : 'streams'}`;
  return global ? `${streams} and as global fallback` : streams;
}

/** One line of the "Used by" list of a file. `stream` is empty for the global fallback. */
export interface UseRow {
  stream: string;
  /** What the file is there, in words. */
  role: string;
}

/** The places that use a file, one row each, the global fallback first. */
export function useRows(file: Pick<MediaFile, 'used_by'>): UseRow[] {
  const rows = file.used_by.map((u) => ({
    stream: u.stream,
    role: u.input === GLOBAL_FALLBACK ? 'Global fallback for every stream without its own' : u.input === STREAM_FALLBACK ? 'Fallback of this stream' : `Input "${u.input}"`,
  }));
  return rows.sort((a, b) => Number(b.stream === '') - Number(a.stream === ''));
}

/** Why a file cannot be deleted, or undefined when it can: `Used by 3 streams: remove it there first`. */
export function deleteBlock(file: Pick<MediaFile, 'used_by'>): string | undefined {
  return file.used_by.length === 0 ? undefined : `${usedText(file)}: remove it there first`;
}

/** `PNG`, `JPEG`, `TS` (an uploaded MP4 is stored as TS), `Video` when unknown. */
export function formatText(file: Pick<MediaFile, 'format' | 'kind' | 'converted_from'>): string {
  const f = file.format.toUpperCase();
  return file.converted_from ? `${file.converted_from.toUpperCase()} (stored as ${f})` : f || (file.kind === 'video' ? 'Video' : 'Picture');
}

/** `PNG · 1920×1080 · 804 kB` for the tile; a video also shows its length. */
export function metaText(file: MediaFile, size: (n: number) => string): string {
  const parts: string[] = [file.format.toUpperCase()];
  if (file.width && file.height) parts.push(`${file.width}×${file.height}`);
  if (file.duration_s != null && file.duration_s > 0) parts.push(clockOf(file.duration_s));
  parts.push(size(file.size_bytes));
  return parts.join(' · ');
}

export type MediaFilter = 'all' | 'picture' | 'video' | 'unused';
export type MediaSort = 'name' | 'size' | 'newest';

/** The files that match the search and the filter, in the chosen order. */
export function arrange(items: MediaFile[], query: string, filter: MediaFilter, sort: MediaSort): MediaFile[] {
  const q = query.trim().toLowerCase();
  const out = items.filter((m) => {
    if (q !== '' && !m.name.toLowerCase().includes(q)) return false;
    if (filter === 'picture' || filter === 'video') return m.kind === filter;
    if (filter === 'unused') return m.used_by.length === 0;
    return true;
  });
  const by: Record<MediaSort, (a: MediaFile, b: MediaFile) => number> = {
    name: (a, b) => a.name.localeCompare(b.name, 'en', { numeric: true, sensitivity: 'base' }),
    size: (a, b) => b.size_bytes - a.size_bytes,
    newest: (a, b) => b.created_ms - a.created_ms,
  };
  return out.sort(by[sort]);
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
