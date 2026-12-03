// The fallback of a stream as a config value (`settings.failover.fallback` for every stream,
// `streams[].backup.fallback` for one): a picture, a looping clip, another stream of this server, a
// stream of a cluster node or linked server, or "none". The server appends the fallback in force as
// the stream's last input; a stream whose last input is a picture or a looping clip of its own
// keeps that one. See docs/failover.md "Global fallback".
//
// No imports of components or live state: the unit tests load this file too.

/** The config value (see `Fallback` in config-types.ts). */
export type FallbackValue =
  | 'none'
  | { image: { path?: string | null; url?: string | null; text?: string | null } }
  | { file: { path: string; loop?: boolean } }
  | { stream: string }
  | { gammity: { from: string[]; stream: string; stage?: string | null; transport?: string; latency_ms?: number | null } };

/** What the picker shows: unset (the global one, or none for the global setting itself), none, ... */
export type FallbackMode = 'unset' | 'none' | 'picture' | 'video' | 'stream';

type Obj = Record<string, unknown>;

/** The mode of a value. */
export function fallbackMode(v: unknown): FallbackMode {
  if (v === undefined || v === null) return 'unset';
  if (v === 'none') return 'none';
  if (typeof v !== 'object') return 'unset';
  const o = v as Obj;
  if ('image' in o) return 'picture';
  if ('file' in o) return 'video';
  return 'stream';
}

/** The fresh value of a mode (keeps the picture, clip or stream of `prev` when the mode stays). */
export function withMode(prev: unknown, mode: FallbackMode): FallbackValue | undefined {
  if (fallbackMode(prev) === mode) return prev as FallbackValue | undefined;
  switch (mode) {
    case 'unset':
      return undefined;
    case 'none':
      return 'none';
    case 'picture':
      return { image: { path: '' } };
    case 'video':
      return { file: { path: '' } };
    case 'stream':
      return { stream: '' };
  }
}

/**
 * The fallback for an input config the stream picker made: a `stream` input (this server) or a
 * `gammity` input (a cluster node or linked server). `undefined` for anything else.
 */
export function fromInput(input: Obj | null | undefined): FallbackValue | undefined {
  if (!input) return undefined;
  if (input.type === 'stream' && typeof input.stream === 'string') return { stream: input.stream };
  if (input.type === 'gammity' && Array.isArray(input.from) && typeof input.stream === 'string') {
    const g: { from: string[]; stream: string; stage?: string; transport?: string; latency_ms?: number } = {
      from: (input.from as unknown[]).map(String),
      stream: input.stream,
    };
    if (typeof input.stage === 'string') g.stage = input.stage;
    if (typeof input.transport === 'string' && input.transport !== 'auto') g.transport = input.transport;
    if (typeof input.latency_ms === 'number') g.latency_ms = input.latency_ms;
    return { gammity: g };
  }
  return undefined;
}

/** The input config the stream picker shows for a stream fallback (`null` for anything else). */
export function toInput(v: unknown): Obj | null {
  if (!v || typeof v !== 'object') return null;
  const o = v as Obj;
  if (typeof o.stream === 'string') return { type: 'stream', id: 'fallback', stream: o.stream };
  const g = o.gammity as Obj | undefined;
  if (g) return { type: 'gammity', id: 'fallback', ...g };
  return null;
}

/** The last part of a path or URL ("/var/lib/gammity/media/slate.png" -> "slate.png"). */
function baseName(p: string): string {
  const cut = p.split(/[/\\]/).filter(Boolean);
  return cut.length > 0 ? cut[cut.length - 1] : p;
}

/** What a fallback is, in words: "picture slate.png", "video loop.ts", "stream news", "stream news on hq". */
export function describeValue(v: unknown, name: (id: string) => string = (id) => id): string {
  if (v === 'none') return 'none';
  if (!v || typeof v !== 'object') return 'none';
  const o = v as Obj;
  const image = o.image as Obj | undefined;
  if (image) {
    const where = String(image.path ?? image.url ?? '');
    return where ? `picture ${baseName(where)}` : 'picture';
  }
  const file = o.file as Obj | undefined;
  if (file) return file.path ? `video ${baseName(String(file.path))}` : 'video';
  if (typeof o.stream === 'string') return o.stream ? `stream ${name(o.stream)}` : 'stream';
  const g = o.gammity as Obj | undefined;
  if (g) return `stream ${String(g.stream ?? '')} on ${((g.from as unknown[]) ?? []).map(String).join(', ')}`;
  return 'none';
}

/** The `backup.fallback` of a stream status (see `FallbackInfo` in api-types.ts). */
export interface FallbackInfoLike {
  origin: string;
  kind?: string | null;
  input?: string | null;
  target?: string | null;
  skipped?: string | null;
}

/**
 * The line of the Inputs tab: "Global fallback: picture slate.png", "Fallback of this stream: stream
 * news", "Own fallback: the last input", "No fallback".
 */
export function describeInfo(info: FallbackInfoLike | null | undefined, name: (id: string) => string = (id) => id): string {
  if (!info || info.origin === 'none') return 'No fallback';
  const what = (() => {
    const t = info.target ?? '';
    switch (info.kind) {
      case 'image':
        return t ? `picture ${baseName(t)}` : 'picture';
      case 'file':
        return t ? `video ${baseName(t)}` : 'video';
      case 'stream':
        return `stream ${name(t)}`;
      case 'gammity': {
        const [from, stream] = [t.slice(0, t.lastIndexOf('/')), t.slice(t.lastIndexOf('/') + 1)];
        return `stream ${stream} on ${from}`;
      }
      default:
        return 'an input';
    }
  })();
  switch (info.origin) {
    case 'own':
      return `Own fallback: ${what} (the last input)`;
    case 'stream':
      return `Fallback of this stream: ${what}`;
    case 'global':
      return `Global fallback: ${what}`;
    default:
      return 'No fallback';
  }
}

// ---- the one control on a stream's Inputs tab ------------------------------------------------
//
// A stream has two places a fallback can live: its own last input (a picture or a looping clip,
// edited in the input list) and `backup.fallback` (follow the server default, none, or another
// stream). The control shows them as one choice; these functions derive its mode from both and
// keep the two sides clean when the mode changes.

/** What the control shows for one stream. */
export type StreamFallbackMode = 'default' | 'none' | 'picture' | 'video' | 'stream';

type InputLike = Record<string, unknown>;

/** The own-input fallback of a stream: its last input when that is a picture or a looping clip. */
export function ownFallbackKind(inputs: readonly InputLike[] | null | undefined): 'picture' | 'video' | null {
  const list = inputs ?? [];
  const last = list.length > 0 ? list[list.length - 1] : undefined;
  if (last?.type === 'image') return 'picture';
  if (last?.type === 'file' && last?.loop !== false && list.length > 1) return 'video';
  return null;
}

/** The mode of a stream: an own input wins over `backup.fallback`, as it does on the server. */
export function streamFallbackMode(inputs: readonly InputLike[] | null | undefined, fallback: unknown): StreamFallbackMode {
  const own = ownFallbackKind(inputs);
  if (own) return own;
  const m = fallbackMode(fallback);
  if (m === 'none') return 'none';
  if (m === 'stream') return 'stream';
  return 'default';
}

/**
 * The inputs and `backup.fallback` after the user picks `next`. Leaving picture or video removes
 * the own fallback input; picking picture or video clears `backup.fallback` (an own input wins
 * anyway); none and stream set it; "default" unsets it. `newId` names a fresh own input. Returns
 * the same arrays and value when nothing changes.
 */
export function applyStreamMode(
  inputs: readonly InputLike[],
  fallback: unknown,
  next: StreamFallbackMode,
  newId = 'fallback',
): { inputs: InputLike[]; fallback: FallbackValue | undefined } {
  const current = streamFallbackMode(inputs, fallback);
  if (next === current) return { inputs: inputs as InputLike[], fallback: fallback as FallbackValue | undefined };
  const own = ownFallbackKind(inputs) !== null;
  const keep = own ? inputs.slice(0, -1) : [...inputs];
  switch (next) {
    case 'picture':
    case 'video': {
      const id = own ? String(inputs[inputs.length - 1]?.id ?? newId) : newId;
      const input: InputLike = next === 'picture' ? { id, type: 'image', path: '' } : { id, type: 'file', path: '', loop: true };
      return { inputs: [...keep, input], fallback: undefined };
    }
    case 'none':
      return { inputs: keep, fallback: 'none' };
    case 'stream':
      return { inputs: keep, fallback: fallbackMode(fallback) === 'stream' ? (fallback as FallbackValue) : { stream: '' } };
    case 'default':
      return { inputs: keep, fallback: undefined };
  }
}
