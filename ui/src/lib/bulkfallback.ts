// "Set fallback" of the bulk editor: what the server's `set_fallback` action does to a stream,
// worked out here so the review can show the change per stream before anything is saved. The
// rules are those of `crates/gammity-api/src/routes/bulk_fallback.rs`; the server is the
// authority and the review also shows its own plan.
//
// A stream's fallback is its last input when that is an `image` input (a slate) or a looping
// `file` input with another input in front of it. It is replaced (id, priority, timeout and
// enabled flag stay) or appended with the lowest priority. A stream that is a rendition of a
// transcoder (an enabled `transcode` input) is left out: a fallback there bypasses the
// transcoder. A stream that is transcoded inline needs nothing special.
//
// No Svelte imports: the unit tests load this file too (`npm run test:unit`).

import { uniqueId } from './ids.ts';
import { stableJson } from './streamedit.ts';

type Obj = Record<string, unknown>;

export interface FallbackSpec {
  kind: 'picture' | 'video' | 'none';
  /** The absolute path of the library file (not for `none`). */
  path?: string;
  /** Text drawn on a picture. */
  text?: string;
}

const inputsOf = (stream: Obj): Obj[] => (Array.isArray(stream.inputs) ? (stream.inputs as Obj[]) : []);

/** The index of the fallback of a stream: its last input when that is a slate or a looping file behind another input. */
export function fallbackIndex(inputs: Obj[]): number | undefined {
  const last = inputs.length - 1;
  if (last < 0) return undefined;
  const input = inputs[last];
  if (input.type === 'image') return last;
  if (input.type === 'file' && input.loop !== false && inputs.length > 1) return last;
  return undefined;
}

/** Why the stream is left out of the change, or undefined. */
export function fallbackSkip(stream: Obj, spec: FallbackSpec): string | undefined {
  const inputs = inputsOf(stream);
  const rendition = inputs.find((i) => i.type === 'transcode' && i.enabled !== false);
  if (rendition) return `a rendition of transcoder ${String(rendition.transcoder)}: put the fallback on its source stream`;
  const index = fallbackIndex(inputs);
  if (spec.kind === 'none') {
    if (index === undefined) return 'has no fallback';
    if (inputs.length === 1) return 'its only input is the picture, it cannot be removed';
    return undefined;
  }
  if (inputs.length === 0) return 'has no inputs';
  return undefined;
}

/** The stream after the change (a copy); the same stream when it is left out. */
export function applyFallback(stream: Obj, spec: FallbackSpec): Obj {
  if (fallbackSkip(stream, spec) !== undefined) return stream;
  const inputs = inputsOf(stream);
  const index = fallbackIndex(inputs);
  if (spec.kind === 'none') return { ...stream, inputs: inputs.filter((_, i) => i !== index) };
  const old = index === undefined ? undefined : inputs[index];
  const next: Obj = { id: old?.id ?? uniqueId('fallback', inputs.map((i) => String(i.id))) };
  next.type = spec.kind === 'picture' ? 'image' : 'file';
  next.path = spec.path ?? '';
  if (spec.kind === 'picture' && spec.text) next.text = spec.text;
  for (const key of ['enabled', 'timeout_s']) if (old && old[key] !== undefined) next[key] = old[key];
  if (old && old.priority !== undefined) next.priority = old.priority;
  else if (!old) {
    const explicit = inputs.map((i) => i.priority).filter((p): p is number => typeof p === 'number');
    if (explicit.length > 0) next.priority = Math.max(Math.max(...explicit), inputs.length) + 1;
  }
  const list = [...inputs];
  if (index === undefined) list.push(next);
  else list[index] = next;
  return { ...stream, inputs: list };
}

export interface FallbackPreview {
  id: string;
  before: string;
  after: string;
}

/** Each stream as text before and after, for the per-stream diff of the review. */
export function previewFallback(config: unknown, ids: string[], spec: FallbackSpec): FallbackPreview[] {
  const streams = (((config as Obj | null)?.streams ?? []) as Obj[]).filter((s) => ids.includes(String(s.id)));
  return ids.flatMap((id) => {
    const stream = streams.find((s) => s.id === id);
    return stream ? [{ id, before: stableJson(stream, 2), after: stableJson(applyFallback(stream, spec), 2) }] : [];
  });
}
