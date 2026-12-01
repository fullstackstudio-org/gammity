// Addresses of the catch-up files of an archive below a play listener, and the formats a clip can
// be exported in. The names are the ones of docs/dvr.md ("Catch-up over HLS"); building them here
// needs no request, so viewers (observers too) can play and download what the access rules admit.

const dir = (stream: string) => `/dvr/${encodeURIComponent(stream)}`;

/** Unix seconds from milliseconds, rounded down (the playlist snaps outward to segments anyway). */
export const startSeconds = (ms: number): number => Math.floor(ms / 1000);

/** The VOD playlist of `[from, from + duration)`. */
export const vodPath = (stream: string, fromS: number, durationS: number): string => `${dir(stream)}/index-${fromS}-${durationS}.m3u8`;

/** The playlist from `from` to the live edge; it grows while the recording goes on. */
export const eventPath = (stream: string, fromS: number): string => `${dir(stream)}/index-${fromS}-now.m3u8`;

export interface ClipFormat {
  key: string;
  /** Shown in the format select. */
  label: string;
  /** File extension of the download. */
  ext: string;
  /** Path below a play listener of the clip of `[from, from + duration)`. */
  path: (stream: string, fromS: number, durationS: number) => string;
}

/**
 * The formats of the export. Only MPEG-TS today; a format added here (MP4, fMP4) shows up in the
 * export tool's select, which is hidden while there is just one.
 */
export const CLIP_FORMATS: ClipFormat[] = [
  { key: 'ts', label: 'MPEG-TS (.ts)', ext: 'ts', path: (stream, fromS, durationS) => `${dir(stream)}/archive-${fromS}-${durationS}.ts` },
];

/** Whole seconds covering `[fromMs, toMs)`: start rounded down, length rounded up, at least one second. */
export function clipRange(fromMs: number, toMs: number): { fromS: number; durationS: number } {
  const fromS = Math.floor(fromMs / 1000);
  return { fromS, durationS: Math.max(1, Math.ceil(toMs / 1000) - fromS) };
}
