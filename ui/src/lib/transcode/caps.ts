// What the capability probe says about the codecs and hardware families of this node, as the
// forms need it: an option is flagged when the probe knows it cannot work here. Without a probe
// result (still loading, or ffmpeg missing) nothing is flagged as unavailable that is not known
// to be missing.

import type { EncoderFamily, TranscodingCapabilities } from '../api-types';

export type Caps = TranscodingCapabilities | null;

/** The software encoder gammity prefers for each codec. */
export const SW_ENCODER: Record<string, string> = {
  h264: 'libx264',
  hevc: 'libx265',
  mpeg2: 'mpeg2video',
  av1: 'libsvtav1',
};

/** The software encoders of a codec in the order gammity tries them (AV1 falls back to libaom-av1). */
export const SW_ENCODERS: Record<string, string[]> = {
  ...Object.fromEntries(Object.entries(SW_ENCODER).map(([c, e]) => [c, [e]])),
  av1: ['libsvtav1', 'libaom-av1'],
};

/** Where AV1 plays, shown next to the codec choice. */
export const AV1_PLAYERS =
  'About half the bit rate of H.264 at the same quality. Plays in current Chrome, Edge and Firefox, and in Safari on Apple devices with AV1 hardware (iPhone 15 Pro, M3 Macs or newer); older TVs and set-top boxes cannot. HLS needs fMP4 segments.';

export interface Choice {
  ok: boolean;
  /** Why the option does not work here (shown next to it). */
  reason?: string;
  /** Something to know about an option that works (shown as a hint). */
  note?: string;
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
  const names = SW_ENCODERS[codec];
  if (!names) return OK;
  const present = names.filter((n) => caps.encoders.some((e) => e.name === n));
  if (present.length === 0) return { ok: false, reason: `this ffmpeg has no ${names.join(' or ')}` };
  // An encoder works when its test passed or did not run; one whose test failed does not.
  const failed = (n: string) => {
    const tested = caps.tests.filter((t) => t.family === 'software' && t.encoder === n);
    return tested.length > 0 && !tested.some((t) => t.ok);
  };
  const working = present.find((n) => !failed(n));
  if (!working) {
    const t = caps.tests.find((x) => x.family === 'software' && x.encoder === present[0] && !x.ok);
    return { ok: false, reason: `${present[0]} failed its test: ${t?.error ?? 'unknown error'}` };
  }
  return working === names[0] ? OK : { ok: true, note: `encoded with ${working} (this ffmpeg has no working ${names[0]})` };
}

/** The hardware each family needs for AV1 encoding. */
const AV1_HW: Record<string, string> = {
  nvenc: 'NVIDIA needs an RTX 40 (Ada) or newer',
  qsv: 'Intel needs Arc or a Meteor Lake or newer iGPU',
  vaapi: 'it needs Intel Arc or newer, or AMD RX 7000 or newer',
  amf: 'AMD needs an RX 7000 (RDNA3) or newer',
};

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
      // AV1 that the device cannot encode runs on the CPU in the same transcoder.
      const sw = codec === 'av1' ? softwareChoice(caps, codec) : { ok: false };
      base = sw.ok
        ? { ok: true, note: `no ${family} device passed the AV1 test (${AV1_HW[family] ?? 'it needs newer hardware'}): AV1 is encoded on the CPU` }
        : { ok: false, reason: `no ${family} device passed the ${codec} test` };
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
