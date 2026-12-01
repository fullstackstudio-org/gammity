// Which tracks a rendition copies and which it transcodes, and the check that a ladder does
// transcode something. Pure functions on plain config objects (see crates/gammity-config/src/
// validate/transcode.rs, `copies_everything`, for the same rule on the server).

type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

/** What an audio setup does: copy the tracks, encode them, or (when unset) take the default. */
export type AudioMode = 'inherit' | 'encode' | 'copy';

/** The mode of an audio setup. An empty setup inherits; a setup with a codec other than copy encodes. */
export function audioMode(audio: Obj | null | undefined): AudioMode {
  if (audio === undefined || audio === null) return 'inherit';
  if (audio.codec === 'copy') return 'copy';
  return 'encode';
}

/** Whether the video of a rendition is copied. */
export function videoCopied(rendition: Obj): boolean {
  return rendition.video === 'copy';
}

/** The audio codec that applies when nothing says otherwise: AAC. */
const DEFAULT_AUDIO = 'aac';

/**
 * Whether every rendition passes the video and all the audio through, so the transcoder
 * transcodes nothing. `entry` is the transcoder (or profile), `profile` the profile it names.
 */
export function copiesEverything(entry: Obj, profile?: Obj): boolean {
  const renditions: Obj[] = (entry.renditions?.length ? entry.renditions : profile?.renditions) ?? [];
  if (renditions.length === 0) return false;
  const defaultCodec: string = entry.audio?.codec ?? profile?.audio?.codec ?? DEFAULT_AUDIO;
  const tracks: Obj[] = (entry.audio_tracks?.length ? entry.audio_tracks : profile?.audio_tracks) ?? [];
  // The builder's order: the rendition's audio over the track's over the default.
  return renditions.every((r) => {
    const copied = (trackCodec?: string) => (r.audio?.codec ?? trackCodec ?? defaultCodec) === 'copy';
    return videoCopied(r) && (tracks.length === 0 ? copied() : tracks.every((t) => copied(t.audio?.codec)));
  });
}

/** The hint shown above the ladder when it transcodes nothing; null otherwise. */
export function copyHint(entry: Obj, profile?: Obj): string | null {
  return copiesEverything(entry, profile)
    ? 'Every rendition copies both the video and the audio, so nothing is transcoded. Transcode the video or the audio of at least one rendition, or read the stream directly.'
    : null;
}
