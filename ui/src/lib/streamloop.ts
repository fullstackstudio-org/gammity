// Loop check for a stream used as the input of another stream (`type: "stream"`, same server). Which streams may
// be picked: not the stream itself and no stream that would close a loop (a stream that already
// takes this one as input, directly or through other streams). The server checks this too and
// says so at the field; this only keeps the picker from offering a choice that cannot work.
//
// No imports of components or live state: the unit tests load this file too.

/** What the loop check needs of a stream: its id and its inputs. */
export interface StreamLike {
  id: string;
  inputs?: { type?: string; enabled?: boolean; stream?: unknown }[];
}

/** The ids a stream takes as `stream` input (enabled inputs only: an off input is never started). */
export function takenStreams(stream: StreamLike | undefined): string[] {
  const out: string[] = [];
  for (const i of stream?.inputs ?? []) {
    if (i?.type === 'stream' && i.enabled !== false && typeof i.stream === 'string' && i.stream !== '') out.push(i.stream);
  }
  return out;
}

/**
 * Whether `self` taking `candidate` as input would make a loop: `candidate` is `self`, or `candidate`
 * reads `self` through any chain of `stream` inputs. `streams` is the config of the other streams
 * by id; what `self` reads itself does not matter (it is the one changing).
 */
export function wouldLoop(streams: Record<string, StreamLike>, self: string, candidate: string): boolean {
  if (candidate === self) return true;
  const seen = new Set<string>();
  const todo = [candidate];
  while (todo.length > 0) {
    const id = todo.pop() as string;
    if (id === self) return true;
    if (seen.has(id)) continue;
    seen.add(id);
    todo.push(...takenStreams(streams[id]));
  }
  return false;
}

/** One stream the picker offers. */
export interface StreamChoice {
  id: string;
  name: string;
  /** The stream state (`onair`, `idle`, ...). */
  status: string;
  codec: string | null;
  bitrate_bps: number;
}

/** The row fields the picker reads (a subset of `StreamRow`). */
export interface RowLike {
  id: string;
  name: string;
  status: string;
  video_codec?: string | null;
  bitrate_bps: number;
  /** A part of a stream that is transcoded inline: not a stream of its own. */
  part_of?: string | null;
}

/**
 * The streams of this server that stream `self` may take as input, in the order of `rows`, filtered
 * by `query` (id or name, case-insensitive). The streams left out because they would make a loop
 * are counted in `looping`.
 */
export function streamChoices(
  rows: RowLike[],
  streams: Record<string, StreamLike>,
  self: string,
  query = '',
): { choices: StreamChoice[]; looping: number } {
  const q = query.trim().toLowerCase();
  let looping = 0;
  const choices: StreamChoice[] = [];
  for (const r of rows) {
    if (r.id === self || r.part_of) continue;
    if (wouldLoop(streams, self, r.id)) {
      looping += 1;
      continue;
    }
    if (q !== '' && !r.id.toLowerCase().includes(q) && !r.name.toLowerCase().includes(q)) continue;
    choices.push({ id: r.id, name: r.name, status: r.status, codec: r.video_codec ?? null, bitrate_bps: r.bitrate_bps });
  }
  return { choices, looping };
}

/** The config of the input that takes stream `stream`: its id is `stream-<id>`, numbered when taken. */
export function streamInputConfig(stream: string, id: string): { type: 'stream'; id: string; stream: string } {
  return { type: 'stream', id, stream };
}
