// Bulk actions on the media library: which of the ticked files a delete can take, which it must
// skip (a file or one of its variants is in use), and which ticked files a variant recipe fits.
// Pure, so the dialog and the unit tests use the same rules. The server has the last word: it
// refuses a delete with 409 `media_in_use`, and deleting an original removes its unused variants.

import type { MediaFile, MediaKind } from './api-types.ts';
import { usedGlobally, usedStreams, variantsOf, withFamilyUse } from './media.ts';

export interface DeleteSkip {
  file: MediaFile;
  /** Where it is used: `stream npo1`, `streams a, b`, `global fallback`. */
  reason: string;
}

export interface DeletePlan {
  /** The originals that can go. */
  remove: MediaFile[];
  /** The originals that stay, with why. */
  skipped: DeleteSkip[];
  /** How many variants go along with the originals in `remove`. */
  variants: number;
}

/** Where a file (with the use of its variants) is used, in words. */
export function whereUsed(file: Pick<MediaFile, 'used_by'>): string {
  const streams = usedStreams(file);
  const parts: string[] = [];
  if (streams.length > 0) parts.push(`${streams.length === 1 ? 'stream' : 'streams'} ${streams.join(', ')}`);
  if (usedGlobally(file)) parts.push('global fallback');
  return parts.join(' and ') || 'in use';
}

/** Splits `files` (originals) in those that can be deleted and those that are in use, own use or a variant's. */
export function planDelete(files: MediaFile[], items: MediaFile[]): DeletePlan {
  const plan: DeletePlan = { remove: [], skipped: [], variants: 0 };
  for (const f of files) {
    const kids = variantsOf(items, f.id);
    const family = withFamilyUse(f, kids);
    if (family.used_by.length > 0) {
      plan.skipped.push({ file: f, reason: whereUsed(family) });
    } else {
      plan.remove.push(f);
      plan.variants += kids.length;
    }
  }
  return plan;
}

/** `2 in use, skipped: slate (stream npo1), clip (global fallback)`; empty when nothing is skipped. */
export function skipText(skipped: DeleteSkip[]): string {
  if (skipped.length === 0) return '';
  return `${skipped.length} in use, skipped: ${skipped.map((s) => `${s.file.name} (${s.reason})`).join(', ')}`;
}

/** The ticked files per kind: a variant recipe is for pictures or for videos, not both. */
export function splitKinds(files: MediaFile[]): Record<MediaKind, MediaFile[]> {
  return { picture: files.filter((f) => f.kind === 'picture'), video: files.filter((f) => f.kind === 'video') };
}

/** The result line of a bulk delete, for the toast. */
export function deleteResult(deleted: number, failed: number, skipped: number): { tone: 'ok' | 'warn'; text: string } {
  const noun = (n: number) => `${n} ${n === 1 ? 'file' : 'files'}`;
  const rest = [failed > 0 ? `${failed} failed` : '', skipped > 0 ? `${skipped} in use, skipped` : ''].filter(Boolean).join(', ');
  return { tone: failed > 0 || deleted === 0 ? 'warn' : 'ok', text: `${noun(deleted)} deleted${rest ? `, ${rest}` : ''}.` };
}
