// What the capability probe says about the codecs and hardware families of this node, as the
// forms need it: an option is flagged when the probe knows it cannot work here. Without a probe
// result (still loading, or ffmpeg missing) nothing is flagged as unavailable that is not known
// to be missing.

import type { EncoderFamily, TranscodingCapabilities } from '../api-types';

export type Caps = TranscodingCapabilities | null;

/** The software encoder gammity uses for each codec. */
export const SW_ENCODER: Record<string, string> = {
  h264: 'libx264',
  hevc: 'libx265',
  mpeg2: 'mpeg2video',
  av1: 'libsvtav1',
};

export interface Choice {
  ok: boolean;
  /** Why the option does not work here (shown next to it). */
  reason?: string;
}

const OK: Choice = { ok: true };

/** Whether ffmpeg itself was found and probed. */
export function ffmpegMissing(caps: Caps): boolean {
  return !!caps && (!!caps.ffmpeg.error || !caps.ffmpeg.version);
}

/** A software encoder for `codec`: listed by ffmpeg (and, when tested, working). */
export function softwareChoice(caps: Caps, codec: string): Choice {
  if (!caps) return OK;
  if (ffmpegMissing(caps)) return { ok: false, reason: 'ffmpeg was not found on this node' };
  const encoder = SW_ENCODER[codec];
  if (!encoder) return OK;
  if (!caps.encoders.some((e) => e.name === encoder)) return { ok: false, reason: `this ffmpeg has no ${encoder}` };
  const tested = caps.tests.filter((t) => t.family === 'software' && t.codec === codec);
  if (tested.length > 0 && !tested.some((t) => t.ok)) return { ok: false, reason: `${encoder} failed its test: ${tested[0].error ?? 'unknown error'}` };
  return OK;
}

/** A hardware family: some device passed an encode test of it. */
export function familyChoice(caps: Caps, family: EncoderFamily): Choice {
  if (!caps || family === 'software') return OK;
  if (ffmpegMissing(caps)) return { ok: false, reason: 'ffmpeg was not found on this node' };
  const tests = caps.tests.filter((t) => t.family === family);
  if (tests.some((t) => t.ok)) return OK;
  if (tests.length > 0) return { ok: false, reason: `every ${family} test failed: ${tests[0].error ?? 'unknown error'}` };
  return { ok: false, reason: `no device for ${family} was found on this node` };
}

/** An encoder for `codec` on a family (or any family with `auto`). */
export function codecChoice(caps: Caps, codec: string, hw: string | null | undefined): Choice {
  if (!caps) return OK;
  const family = (hw ?? 'auto') as string;
  let base: Choice = OK;
  if (family === 'none') base = softwareChoice(caps, codec);
  else if (family === 'auto') {
    const anyHw = (['nvenc', 'qsv', 'vaapi', 'amf'] as EncoderFamily[]).some((f) => caps.tests.some((t) => t.family === f && t.codec === codec && t.ok));
    base = anyHw ? OK : softwareChoice(caps, codec);
  } else if (codec === 'mpeg2') {
    base = { ok: false, reason: 'MPEG-2 is encoded in software only' };
  } else {
    const fam = familyChoice(caps, family as EncoderFamily);
    if (!fam.ok) base = fam;
    else if (!caps.tests.some((t) => t.family === family && t.codec === codec && t.ok)) {
      base = { ok: false, reason: `no ${family} device passed the ${codec} test` };
    }
  }
  if (base.ok && codec === 'av1' && caps.av1_ts.status === 'unsupported') {
    return { ok: false, reason: 'this ffmpeg cannot write AV1 into MPEG-TS' };
  }
  return base;
}

/** The ffmpeg encoder of each audio codec. */
export const AUDIO_ENCODER: Record<string, string> = {
  aac: 'aac',
  mp2: 'mp2',
  opus: 'libopus',
  ac3: 'ac3',
  eac3: 'eac3',
  alaw: 'pcm_alaw',
  mulaw: 'pcm_mulaw',
};

/** An audio encoder for `codec`: listed by this ffmpeg. */
export function audioCodecChoice(caps: Caps, codec: string): Choice {
  if (!caps) return OK;
  if (ffmpegMissing(caps)) return { ok: false, reason: 'ffmpeg was not found on this node' };
  const encoder = AUDIO_ENCODER[codec];
  if (encoder && !caps.encoders.some((e) => e.name === encoder)) return { ok: false, reason: `this ffmpeg has no ${encoder}` };
  return OK;
}

/** Devices to pick for `device`: `auto` and what the probe found, with the vendor. */
export function deviceOptions(caps: Caps): { value: string; label: string }[] {
  const out = [{ value: 'auto', label: 'Automatic (GPU manager picks)' }];
  for (const d of caps?.devices ?? []) {
    const key = d.index != null ? String(d.index) : (d.render_node ?? d.id);
    out.push({ value: key, label: `${d.name ?? d.id} (${d.vendor}, ${d.id})` });
  }
  return out;
}

/** How many sessions of encoders passed at all, for a one-line summary. */
export function summary(caps: Caps): string {
  if (!caps) return 'Capabilities are loading.';
  if (ffmpegMissing(caps)) return 'ffmpeg was not found: transcoders stay unavailable.';
  const fams = (['nvenc', 'qsv', 'vaapi', 'amf'] as EncoderFamily[]).filter((f) => caps.tests.some((t) => t.family === f && t.ok));
  const codecs = ['h264', 'hevc', 'mpeg2', 'av1'].filter((c) => softwareChoice(caps, c).ok);
  return `ffmpeg ${caps.ffmpeg.version ?? ''}: software ${codecs.join(', ') || 'none'}${fams.length > 0 ? `; hardware ${fams.join(', ')}` : '; no hardware encoders'}`;
}
