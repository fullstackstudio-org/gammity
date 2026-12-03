// Media variants, pure parts: how a recipe reads in words, the size presets, the checks and the
// recipe a form makes, the one-click suggestions and how the pickers list an original with its
// variants. No Svelte imports: the unit tests load this file too (`npm run test:unit`).
//
// The types live in ./media.ts (temporary, see the TODO-generated block there).

import type { MediaItem, PictureFit, PictureRecipe, PictureToVideoRecipe, Recipe, VideoRecipe, VideoToPictureRecipe } from './media.ts';

// ---- sizes ------------------------------------------------------------------------------------

export type SizeKey = 'original' | '1080' | '720' | '576' | 'custom';

/** The size presets of both forms. A picture is made at exactly this size; a video keeps its aspect ratio (only the height is set). */
export const SIZES: { key: SizeKey; label: string; width?: number; height?: number }[] = [
  { key: 'original', label: 'Original' },
  { key: '1080', label: '1080p', width: 1920, height: 1080 },
  { key: '720', label: '720p', width: 1280, height: 720 },
  { key: '576', label: '576p', width: 1024, height: 576 },
  { key: 'custom', label: 'Custom' },
];

const preset = (key: SizeKey) => SIZES.find((s) => s.key === key);

/** The bounds of a custom size, in pixels. */
export const SIZE_MIN = 16;
export const SIZE_MAX = 8192;

/** `1280×720` for a picture, `720p` for a video (a known height), `1280 px wide`, or `original size`. */
export function sizeText(width: number | null | undefined, height: number | null | undefined, pixels: boolean): string {
  if (width && height) {
    const named = SIZES.find((s) => s.width === width && s.height === height);
    return named && !pixels ? named.label : `${width}×${height}`;
  }
  if (height) return pixels ? `${height} px high` : `${height}p`;
  if (width) return `${width} px wide`;
  return 'original size';
}

/** 3000 as `3 Mbit/s`, 800 as `800 kbit/s`. */
export function kbpsText(kbps: number): string {
  return kbps >= 1000 ? `${+(kbps / 1000).toFixed(1)} Mbit/s` : `${kbps} kbit/s`;
}

// ---- a recipe in words ------------------------------------------------------------------------

/** The defaults of a video made of a picture (the server's too). */
export const DEFAULT_CLIP_S = 10;
export const DEFAULT_FPS = 25;

const VIDEO_WORD = { copy: 'Original video', h264: 'H.264', hevc: 'H.265' } as const;

/** `JPEG · 1280×720`, `H.264 + AAC · 720p · 3 Mbit/s`: what a variant is, on one line. */
export function recipeSummary(recipe: Recipe): string {
  if (recipe.kind === 'picture_to_video') {
    const codec = recipe.video === 'hevc' ? 'H.265' : 'H.264';
    const size = recipe.width || recipe.height ? ` ${sizeText(recipe.width, recipe.height, false)}` : '';
    const parts = [`Video ${recipe.duration_s ?? DEFAULT_CLIP_S} s`, `${codec}${size}`];
    if (recipe.fps && recipe.fps !== DEFAULT_FPS) parts.push(`${recipe.fps} fps`);
    if (recipe.video_bitrate_kbps) parts.push(kbpsText(recipe.video_bitrate_kbps));
    if (recipe.audio === 'none') parts.push('no audio');
    return `${parts.join(' · ')} from picture`;
  }
  if (recipe.kind === 'video_to_picture') {
    const at = recipe.at_s ?? 0;
    const parts = ['Picture', `${recipe.format === 'jpeg' ? 'JPEG' : 'PNG'}${recipe.width || recipe.height ? ` ${sizeText(recipe.width, recipe.height, true)}` : ''}`, at > 0 ? `frame at ${at} s` : 'first frame'];
    return `${parts.join(' · ')} from video`;
  }
  if (recipe.kind === 'picture') {
    const parts = [recipe.format === 'jpeg' ? 'JPEG' : 'PNG', sizeText(recipe.width, recipe.height, true)];
    if (recipe.width && recipe.height && recipe.fit && recipe.fit !== 'contain') parts.push(recipe.fit === 'cover' ? 'cropped to fill' : 'stretched');
    if (recipe.format === 'jpeg' && recipe.quality) parts.push(`quality ${recipe.quality}`);
    return parts.join(' · ');
  }
  const v = recipe.video;
  const a = recipe.audio;
  let codecs: string;
  if (v === 'copy' && a === 'copy') codecs = 'Copy of the original';
  else if (a === 'none') codecs = `${VIDEO_WORD[v]}, no audio`;
  else if (a === 'copy') codecs = `${VIDEO_WORD[v]} + original audio`;
  else codecs = `${VIDEO_WORD[v]} + AAC`;
  const parts = [codecs];
  if (v !== 'copy') {
    if (recipe.width || recipe.height) parts.push(sizeText(recipe.width, recipe.height, false));
    if (recipe.fps) parts.push(`${recipe.fps} fps`);
    if (recipe.video_bitrate_kbps) parts.push(kbpsText(recipe.video_bitrate_kbps));
  }
  return parts.join(' · ');
}

/** A short title for a one-click suggestion: `JPEG 1080p`, `H.264 + AAC for transcoding`. */
function pictureTitle(r: PictureRecipe): string {
  const named = SIZES.find((s) => s.width === r.width && s.height === r.height && s.key !== 'custom');
  return `${r.format === 'jpeg' ? 'JPEG' : 'PNG'}${named && r.width ? ` ${named.label}` : ''}`;
}

/** Whether two recipes make the same file (what the server calls "the same variant"). */
export function sameRecipe(a: Recipe, b: Recipe): boolean {
  const fit = (r: { width?: number | null; height?: number | null; fit?: PictureFit }) => (r.width && r.height ? (r.fit ?? 'contain') : '');
  const norm = (r: Recipe) =>
    JSON.stringify(
      r.kind === 'picture'
        ? ['p', r.format, r.width ?? 0, r.height ?? 0, fit(r), r.format === 'jpeg' ? (r.quality ?? 0) : 0]
        : r.kind === 'picture_to_video'
          ? ['pv', r.video, r.duration_s ?? DEFAULT_CLIP_S, r.width ?? 0, r.height ?? 0, fit(r), r.fps ?? DEFAULT_FPS, r.video_bitrate_kbps ?? 0, r.audio ?? 'silence']
          : r.kind === 'video_to_picture'
            ? ['vp', r.at_s ?? 0, r.format, r.width ?? 0, r.height ?? 0, fit(r), r.format === 'jpeg' ? (r.quality ?? 0) : 0]
            : ['v', r.video, r.width ?? 0, r.height ?? 0, r.fps ?? 0, r.video_bitrate_kbps ?? 0, r.audio, r.audio_bitrate_kbps ?? 0],
    );
  return norm(a) === norm(b);
}

// ---- bit rate ---------------------------------------------------------------------------------

/**
 * A sensible video bit rate for the height of the picture, in kbit/s: what the "Bit rate" field is
 * prefilled with. H.265 needs about 60 % of it. Without a known height, a 720p-ish value.
 */
export function suggestedBitrate(height: number | undefined, codec: 'h264' | 'hevc' = 'h264'): number {
  const h = height && height > 0 ? height : 720;
  const h264 = h <= 480 ? 1200 : h <= 576 ? 1800 : h <= 720 ? 3000 : h <= 1080 ? 5000 : h <= 1440 ? 9000 : 15000;
  return codec === 'hevc' ? Math.round((h264 * 0.6) / 100) * 100 : h264;
}

// ---- the forms --------------------------------------------------------------------------------

export interface PictureForm {
  format: 'png' | 'jpeg';
  size: SizeKey;
  width: string;
  height: string;
  fit: PictureFit;
  quality: string;
}
export interface VideoForm {
  video: 'copy' | 'h264' | 'hevc';
  size: SizeKey;
  width: string;
  height: string;
  bitrate: string;
  audio: 'copy' | 'aac' | 'none';
  audioBitrate: string;
  fps: string;
}

export const pictureDefaults = (item?: Pick<MediaItem, 'format'>): PictureForm => ({
  format: item?.format === 'jpeg' ? 'png' : 'jpeg',
  size: 'original',
  width: '',
  height: '',
  fit: 'contain',
  quality: '',
});
export const videoDefaults = (): VideoForm => ({ video: 'h264', size: 'original', width: '', height: '', bitrate: '', audio: 'aac', audioBitrate: '', fps: '' });

export interface ClipForm {
  video: 'h264' | 'hevc';
  duration: string;
  size: SizeKey;
  width: string;
  height: string;
  fit: PictureFit;
  fps: string;
  bitrate: string;
  audio: 'silence' | 'none';
}
export interface FrameForm {
  at: string;
  format: 'png' | 'jpeg';
  size: SizeKey;
  width: string;
  height: string;
  fit: PictureFit;
  quality: string;
}
export const clipDefaults = (): ClipForm => ({ video: 'h264', duration: String(DEFAULT_CLIP_S), size: '1080', width: '', height: '', fit: 'contain', fps: '', bitrate: '', audio: 'silence' });
export const frameDefaults = (): FrameForm => ({ at: '0', format: 'jpeg', size: 'original', width: '', height: '', fit: 'contain', quality: '' });

export type Made = { recipe: Recipe } | { problem: string };

/** A whole number from a text field; undefined when empty, NaN when it is not one. */
function whole(text: string): number | undefined {
  const t = text.trim();
  if (t === '') return undefined;
  return /^\d+$/.test(t) ? Number(t) : Number.NaN;
}

/** Width and height of the chosen size, or a problem. */
function sizeOf(size: SizeKey, width: string, height: string, even = false): { width?: number; height?: number } | string {
  if (size === 'original') return {};
  if (size !== 'custom') {
    const p = preset(size);
    return { width: p?.width, height: p?.height };
  }
  const w = whole(width);
  const h = whole(height);
  if (w === undefined && h === undefined) return 'Enter a width, a height or both.';
  for (const [name, v] of [['width', w], ['height', h]] as const) {
    if (v !== undefined && (Number.isNaN(v) || v < SIZE_MIN || v > SIZE_MAX)) return `The ${name} is a whole number from ${SIZE_MIN} to ${SIZE_MAX} pixels.`;
  }
  if (even && ((w !== undefined && w % 2 !== 0) || (h !== undefined && h % 2 !== 0))) return 'A video size must be even: use 1280 rather than 1281.';
  return { ...(w !== undefined ? { width: w } : {}), ...(h !== undefined ? { height: h } : {}) };
}

/** The recipe of a picture form, or what is wrong with it. `source` is the original, to catch a variant that would be a copy of it. */
export function pictureRecipe(form: PictureForm, source?: Pick<MediaItem, 'format'>): Made {
  const size = sizeOf(form.size, form.width, form.height);
  if (typeof size === 'string') return { problem: size };
  const recipe: PictureRecipe = { kind: 'picture', format: form.format, ...size, fit: form.fit };
  if (form.format === 'jpeg') {
    const q = whole(form.quality);
    if (q !== undefined) {
      if (Number.isNaN(q) || q < 1 || q > 100) return { problem: 'The quality is a whole number from 1 to 100.' };
      recipe.quality = q;
    }
  }
  if (source && source.format === form.format && !size.width && !size.height) return { problem: `This is the original: choose another format or size.` };
  return { recipe };
}

/** The height the picture will have, as far as known: what the bit rate suggestion follows. */
export function outputHeight(size: SizeKey, width: string, height: string, source?: Pick<MediaItem, 'width' | 'height'>): number | undefined {
  if (size === 'original') return source?.height ?? undefined;
  if (size !== 'custom') return preset(size)?.height;
  const h = whole(height);
  if (h && !Number.isNaN(h)) return h;
  const w = whole(width);
  if (w && !Number.isNaN(w)) return Math.round((w * 9) / 16);
  return undefined;
}

/** The recipe of a video form, or what is wrong with it. */
export function videoRecipe(form: VideoForm): Made {
  if (form.video === 'copy' && form.audio === 'copy') return { problem: 'Nothing to change: pick another video or audio setting.' };
  const recipe: VideoRecipe = { kind: 'video', video: form.video, audio: form.audio };
  if (form.video !== 'copy') {
    const size = sizeOf(form.size, form.width, form.height, true);
    if (typeof size === 'string') return { problem: size };
    // A preset sets the height only, so a video that is not 16:9 keeps its shape.
    if (form.size === 'custom') Object.assign(recipe, size);
    else if (size.height) recipe.height = size.height;
    const fps = whole(form.fps);
    if (fps !== undefined) {
      if (Number.isNaN(fps) || fps < 1 || fps > 120) return { problem: 'The frame rate is a whole number from 1 to 120.' };
      recipe.fps = fps;
    }
    const rate = whole(form.bitrate);
    if (rate !== undefined) {
      if (Number.isNaN(rate) || rate < 100 || rate > 100_000) return { problem: 'The bit rate is a whole number from 100 to 100000 kbit/s.' };
      recipe.video_bitrate_kbps = rate;
    }
  }
  if (form.audio === 'aac') {
    const rate = whole(form.audioBitrate);
    if (rate !== undefined) {
      if (Number.isNaN(rate) || rate < 32 || rate > 512) return { problem: 'The audio bit rate is a whole number from 32 to 512 kbit/s.' };
      recipe.audio_bitrate_kbps = rate;
    }
  }
  return { recipe };
}

/** The recipe of a picture made into a video, or what is wrong with the form. */
export function clipRecipe(form: ClipForm): Made {
  const seconds = whole(form.duration);
  if (seconds === undefined || Number.isNaN(seconds) || seconds < 1 || seconds > 3600) return { problem: 'The length is a whole number of seconds from 1 to 3600.' };
  const size = sizeOf(form.size, form.width, form.height, true);
  if (typeof size === 'string') return { problem: size };
  const recipe: PictureToVideoRecipe = { kind: 'picture_to_video', video: form.video, duration_s: seconds, ...size, fit: form.fit, audio: form.audio };
  const fps = whole(form.fps);
  if (fps !== undefined) {
    if (Number.isNaN(fps) || fps < 1 || fps > 120) return { problem: 'The frame rate is a whole number from 1 to 120.' };
    recipe.fps = fps;
  }
  const rate = whole(form.bitrate);
  if (rate !== undefined) {
    if (Number.isNaN(rate) || rate < 100 || rate > 50_000) return { problem: 'The bit rate is a whole number from 100 to 50000 kbit/s.' };
    recipe.video_bitrate_kbps = rate;
  }
  return { recipe };
}

/** The recipe of a still frame of a video, or what is wrong with the form. */
export function frameRecipe(form: FrameForm): Made {
  const t = form.at.trim().replace(',', '.');
  const at = t === '' ? 0 : /^\d+(\.\d+)?$/.test(t) ? Number(t) : Number.NaN;
  if (Number.isNaN(at) || at > 86_400) return { problem: 'The position is a number of seconds from 0 to 86400.' };
  const size = sizeOf(form.size, form.width, form.height);
  if (typeof size === 'string') return { problem: size };
  const recipe: VideoToPictureRecipe = { kind: 'video_to_picture', at_s: at, format: form.format, ...size, fit: form.fit };
  if (form.format === 'jpeg') {
    const q = whole(form.quality);
    if (q !== undefined) {
      if (Number.isNaN(q) || q < 1 || q > 100) return { problem: 'The quality is a whole number from 1 to 100.' };
      recipe.quality = q;
    }
  }
  return { recipe };
}

// ---- one-click suggestions --------------------------------------------------------------------

export interface Suggestion {
  key: string;
  label: string;
  /** One line under it, what it is for. */
  hint: string;
  recipe: Recipe;
}

/**
 * What most people want from this file, ready to click: a picture as JPEG (when it is a PNG) and
 * at 1080p or 720p; a video as H.264 + AAC for the transcoder, and at 720p or 576p. Sizes bigger
 * than the file are not offered, and neither is a variant that already exists.
 */
export function suggestions(item: MediaItem, existing: MediaItem[]): Suggestion[] {
  const smaller = (h: number) => !item.height || h < item.height;
  const out: Suggestion[] = [];
  if (item.kind === 'picture') {
    if (item.format !== 'jpeg') out.push({ key: 'jpeg', label: 'JPEG', hint: 'Same size, much smaller file', recipe: { kind: 'picture', format: 'jpeg', fit: 'contain' } });
    for (const key of ['1080', '720'] as const) {
      const p = preset(key);
      if (p?.width && p.height && smaller(p.height)) {
        out.push({ key: `jpeg-${key}`, label: `JPEG ${p.label}`, hint: 'Fits the picture into this size', recipe: { kind: 'picture', format: 'jpeg', width: p.width, height: p.height, fit: 'contain' } });
      }
    }
    out.push({
      key: 'clip',
      label: 'Video loop 10 s (H.264 1080p)',
      hint: 'The picture as a video with silent audio',
      recipe: { kind: 'picture_to_video', video: 'h264', duration_s: DEFAULT_CLIP_S, width: 1920, height: 1080, fit: 'contain', audio: 'silence' },
    });
  } else {
    out.push({
      key: 'frame',
      label: 'Still frame (JPEG)',
      hint: 'A picture of one moment of the video',
      recipe: { kind: 'video_to_picture', at_s: (item.duration_s ?? 0) >= 3 ? 1 : 0, format: 'jpeg', fit: 'contain' },
    });
    out.push({
      key: 'h264',
      label: 'H.264 + AAC for transcoding',
      hint: 'Plays everywhere, also in the transcoder',
      recipe: { kind: 'video', video: 'h264', audio: 'aac', video_bitrate_kbps: suggestedBitrate(item.height ?? undefined) },
    });
    for (const key of ['720', '576'] as const) {
      const p = preset(key);
      if (p?.height && smaller(p.height)) {
        out.push({ key: `h264-${key}`, label: `H.264 + AAC ${p.label}`, hint: 'A lighter version', recipe: { kind: 'video', video: 'h264', audio: 'aac', height: p.height, video_bitrate_kbps: suggestedBitrate(p.height) } });
      }
    }
  }
  return out.filter((s) => !existing.some((v) => v.recipe && sameRecipe(v.recipe, s.recipe)));
}

/** The title of a suggestion made from a recipe (used for the toast). */
export const recipeTitle = (recipe: Recipe): string => (recipe.kind === 'picture' ? pictureTitle(recipe) : recipeSummary(recipe));

/** What a recipe makes: a picture or a video. */
export const resultKind = (recipe: Recipe): 'picture' | 'video' => (recipe.kind === 'picture' || recipe.kind === 'video_to_picture' ? 'picture' : 'video');

// ---- progress ---------------------------------------------------------------------------------

/** `Processing 45%`, or `Processing` when the server does not know how far it is. */
export function progressText(item: Pick<MediaItem, 'progress'>): string {
  const p = item.progress;
  return p == null || !Number.isFinite(p) ? 'Processing' : `Processing ${Math.round(Math.min(1, Math.max(0, p)) * 100)}%`;
}

/** The fill of a progress bar, 0 to 100. */
export const progressPercent = (item: Pick<MediaItem, 'progress'>): number => Math.round(Math.min(1, Math.max(0, item.progress ?? 0)) * 100);

/** The reason an `ffmpeg_missing` answer gives, in plain words. */
export const FFMPEG_MISSING = 'Making variants needs ffmpeg on the server. Install ffmpeg, or set its path under Settings, System (ffmpeg path), and try again.';

// ---- the pickers ------------------------------------------------------------------------------

export interface VersionChoice {
  item: MediaItem;
  /** `Original` or the recipe in words. */
  label: string;
}

/**
 * The versions to choose from for the file stored at `path`: the original first, then its variants
 * that are ready (the others cannot be used yet). Empty when the path is not a library file or the
 * file has no ready variant: then there is nothing to choose.
 */
export function versionChoices(items: MediaItem[], path: string): VersionChoice[] {
  const here = items.find((m) => m.path === path);
  if (!here) return [];
  const root = here.parent ? (items.find((m) => m.id === here.parent) ?? here) : here;
  // Only versions of the kind that is wanted here: a picture picker lists the pictures of the
  // family, a video picker the videos (a video made of a picture is one, the picture is not).
  const ready = items
    .filter((m) => m.parent === root.id && m.kind === here.kind && (m.status ?? 'ready') === 'ready' && m.recipe)
    .sort((a, b) => a.created_ms - b.created_ms);
  const first: VersionChoice[] = root.kind === here.kind ? [{ item: root, label: 'Original' }] : [];
  const all = [...first, ...ready.map((v) => ({ item: v, label: recipeSummary(v.recipe as Recipe) }))];
  return ready.length === 0 ? [] : all;
}

// ---- the question before a one-click variant --------------------------------------------------

/** `Make a JPEG 1920×1080 of slate.png?`, `Make a 10 s H.264 1080p video with silent audio from slate.png?`. */
export function confirmQuestion(name: string, recipe: Recipe): string {
  const size = (w?: number | null, h?: number | null, pixels = true) => (w || h ? ` ${sizeText(w, h, pixels)}` : '');
  switch (recipe.kind) {
    case 'picture':
      return `Make a ${recipe.format === 'jpeg' ? 'JPEG' : 'PNG'}${size(recipe.width, recipe.height)} of ${name}?`;
    case 'picture_to_video': {
      const audio = recipe.audio === 'none' ? 'without audio' : 'with silent audio';
      return `Make a ${recipe.duration_s ?? DEFAULT_CLIP_S} s ${recipe.video === 'hevc' ? 'H.265' : 'H.264'}${size(recipe.width, recipe.height, false)} video ${audio} from ${name}?`;
    }
    case 'video_to_picture': {
      const at = recipe.at_s ?? 0;
      return `Make a ${recipe.format === 'jpeg' ? 'JPEG' : 'PNG'}${size(recipe.width, recipe.height)} still frame ${at > 0 ? `at ${at} s ` : 'at the start '}of ${name}?`;
    }
    default:
      return `Make ${recipeSummary(recipe)} of ${name}?`;
  }
}

/** What the dialog adds: a video is made in the background and takes a while, a picture a moment. */
export function confirmDetail(recipe: Recipe): string {
  return resultKind(recipe) === 'video' ? 'This runs in the background; you can follow it in the list of variants.' : 'This takes a few seconds, in the background.';
}
