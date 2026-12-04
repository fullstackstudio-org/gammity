// What the detailed row of the stream list says about a stream beyond its live numbers: the start
// mode, the inputs with their addresses, a summary of the inline transcoding, how full the DVR
// archive is and which outputs it has. Pure functions on the running config (GET /config) and the
// live row, so the unit tests load this file on its own and the list does no heavy work per row.
// Nothing here guesses: a value that is not in the config or the row comes back as null.

import { targetOf } from './streamcfg.ts';

/** The provisioning source that made and keeps a stream (`provisioned` in its config), or null: the "from <source>" badge. */
export { provisionedOf as managedBy } from './provisionview.ts';

type Obj = Record<string, unknown>;

const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);

/** `Always on` for a stream that runs all the time, `On demand` for one that waits for a viewer. */
export function modeOf(cfg: Obj | undefined): 'Always on' | 'On demand' {
  return cfg && isObj(cfg.on_demand) ? 'On demand' : 'Always on';
}

/** An address without its scheme (`http://host/x` becomes `host/x`): the type is shown next to it. */
export function bareAddress(target: string): string {
  return target.replace(/^[a-z][a-z0-9+.-]*:\/\//i, '');
}

export type InputState = 'active' | 'standby' | 'failed' | 'off';

export interface InputLine {
  id: string;
  type: string;
  /** The full, secret-free address (the server redacts credentials). */
  target: string;
  /** The address without its scheme, for the row. */
  address: string;
  state: InputState;
  /** Priority in the failover order, 1 for the primary input. */
  priority: number;
}

const STATE_WORD: Record<InputState, string> = { active: 'on air', standby: 'standby', failed: 'no signal', off: 'disabled' };

/** The state of an input in words. */
export const inputStateWord = (s: InputState): string => STATE_WORD[s];

/**
 * Every configured input of a stream in failover order with its state: the one on air, the
 * standby ones, and (while the whole stream is down) the ones without signal.
 */
export function inputLines(
  inputs: { id: string; type: string; enabled?: boolean; [key: string]: unknown }[] | undefined,
  activeId: string | null | undefined,
  streamDown: boolean,
): InputLine[] {
  return (inputs ?? []).map((i, n) => {
    const target = targetOf(i);
    const state: InputState = i.enabled === false ? 'off' : i.id === activeId ? 'active' : streamDown ? 'failed' : 'standby';
    return { id: i.id, type: i.type, target, address: bareAddress(target), state, priority: n + 1 };
  });
}

/** Whether the stream runs on a backup input (not its first enabled one), and which priority. */
export function onBackup(lines: InputLine[]): number | null {
  const active = lines.find((l) => l.state === 'active');
  const primary = lines.find((l) => l.state !== 'off');
  if (!active || !primary || active.id === primary.id) return null;
  return active.priority;
}

// ---- transcoding -------------------------------------------------------------------------------

const CODECS: Record<string, string> = {
  h264: 'H.264',
  avc: 'H.264',
  hevc: 'HEVC',
  h265: 'HEVC',
  av1: 'AV1',
  mpeg2: 'MPEG-2',
  vp9: 'VP9',
};

/** A video codec of the config in the words of a broadcaster (`h264` is `H.264`). */
export function codecWord(codec: unknown): string {
  if (typeof codec !== 'string' || codec === '') return '';
  return CODECS[codec.toLowerCase()] ?? codec.toUpperCase();
}

export interface TranscodeSummary {
  /** `720p H.264 · 3 renditions`. */
  text: string;
  renditions: number;
  /** The profile the renditions come from, when one is used. */
  profile?: string;
}

/**
 * The inline transcoding of a stream (`streams[].transcode`) in one line: the size and codec of
 * the biggest rendition and how many there are. Null without a section or with `enabled: false`.
 * A section that names a profile takes the renditions from `transcode_profiles`.
 */
export function transcodeSummary(cfg: Obj | undefined, profiles: unknown): TranscodeSummary | null {
  const t = cfg?.transcode;
  if (!isObj(t) || t.enabled === false) return null;
  const profile = typeof t.profile === 'string' && t.profile !== '' ? t.profile : undefined;
  let renditions: Obj[] = Array.isArray(t.renditions) ? (t.renditions as unknown[]).filter(isObj) : [];
  if (renditions.length === 0 && profile && Array.isArray(profiles)) {
    const p = (profiles as unknown[]).filter(isObj).find((x) => x.id === profile);
    renditions = Array.isArray(p?.renditions) ? (p.renditions as unknown[]).filter(isObj) : [];
  }
  const n = renditions.length;
  const count = n === 0 ? '' : `${n} ${n === 1 ? 'rendition' : 'renditions'}`;
  // The biggest picture leads; `copy` renditions pass the source picture through.
  let top: { height: number; codec: string } | null = null;
  let copy = false;
  for (const r of renditions) {
    const v = r.video;
    if (v === 'copy') {
      copy = true;
      continue;
    }
    if (!isObj(v)) continue;
    const height = typeof v.height === 'number' ? v.height : 0;
    if (!top || height > top.height) top = { height, codec: codecWord(v.codec) };
  }
  const head = top ? [top.height > 0 ? `${top.height}p` : '', top.codec].filter(Boolean).join(' ') : copy ? 'Video copied' : '';
  const text = [head, count].filter(Boolean).join(' · ') || (profile ? `Profile ${profile}` : 'Transcoding');
  return { text, renditions: n, ...(profile ? { profile } : {}) };
}

// ---- DVR ---------------------------------------------------------------------------------------

export interface DvrSummary {
  /** Recording is configured (`streams[].dvr` without `enabled: false`). */
  configured: boolean;
  /** Seconds from the oldest recorded data until now; null while the archive is empty or unknown. */
  depthS: number | null;
  /** Configured retention in hours; null when the archive is only bounded by size or disk. */
  retentionH: number | null;
  /** How far the archive has filled its retention, 0..1; null without a retention or a depth. */
  fill: number | null;
  /** Configured size limit in GB. */
  maxGb: number | null;
}

/**
 * The archive of a stream for the DVR cell: how deep it reaches and, when a retention is set,
 * how far it has filled it. Null for a stream that neither records nor has an archive.
 */
export function dvrSummary(cfg: Obj | undefined, badge: { from_ms?: number | null } | null | undefined, now: number): DvrSummary | null {
  const d = cfg?.dvr;
  const configured = isObj(d) && d.enabled !== false;
  if (!configured && !badge) return null;
  const retentionH = isObj(d) && typeof d.retention_h === 'number' && d.retention_h > 0 ? d.retention_h : null;
  const maxGb = isObj(d) && typeof d.max_size_gb === 'number' && d.max_size_gb > 0 ? d.max_size_gb : null;
  const depthS = badge?.from_ms ? Math.max(0, (now - badge.from_ms) / 1000) : null;
  const fill = retentionH !== null && depthS !== null ? Math.min(1, depthS / (retentionH * 3600)) : null;
  return { configured, depthS, retentionH, fill, maxGb };
}

/** A retention in the shortest exact words: `36 h`, `7 d`, `1 w`. */
export function hoursWord(h: number): string {
  if (h >= 168 && h % 168 === 0) return `${h / 168} w`;
  if (h >= 24 && h % 24 === 0) return `${h / 24} d`;
  return `${h} h`;
}

// ---- outputs -----------------------------------------------------------------------------------

export interface OutputLine {
  id: string;
  type: string;
  label: string;
  target: string;
  enabled: boolean;
}

const OUTPUT_LABELS: Record<string, string> = {
  http_ts: 'HTTP-TS',
  hls: 'HLS',
  dash: 'DASH',
  udp: 'UDP',
  rtp: 'RTP',
  srt: 'SRT',
  rist: 'RIST',
  rtmp: 'RTMP',
  rtsp: 'RTSP',
  webrtc: 'WebRTC',
};

/** The type of an output as a quiet label: protocols in capitals, the rest as a word (`Preview`). */
export function outputLabel(type: string): string {
  return OUTPUT_LABELS[type] ?? type.charAt(0).toUpperCase() + type.slice(1).replace(/_/g, ' ');
}

/** The outputs of a stream, in config order, with their type label and address. */
export function outputLines(outputs: { id: string; type: string; enabled?: boolean; [key: string]: unknown }[] | undefined): OutputLine[] {
  return (outputs ?? []).map((o) => ({ id: o.id, type: o.type, label: outputLabel(o.type), target: targetOf(o), enabled: o.enabled !== false }));
}

/** The distinct type labels of the outputs, in config order (`HTTP-TS`, `HLS`, ...). */
export function outputKindLabels(lines: OutputLine[]): string[] {
  return [...new Set(lines.map((l) => l.label))];
}
