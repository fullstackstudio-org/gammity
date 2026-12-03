// Packet captures of a stream (`/captures`): the words and numbers of the dialog and the list.

import type { PacketCapture, PacketCaptureFormat, PacketCaptureSide, PacketCaptureStart } from './api-types';

/** The lengths offered, in seconds. The server takes 1 to 600. */
export const DURATIONS = [10, 30, 60, 120, 300, 600];
/** Default length, as the server's. */
export const DEFAULT_SECONDS = 30;

/** "30 s", "2 min", "10 min". */
export function durationWord(seconds: number): string {
  if (seconds < 60) return `${seconds} s`;
  const m = seconds / 60;
  return Number.isInteger(m) ? `${m} min` : `${seconds} s`;
}

/** What a capture says about where it came from: "Input udp", "Output srt". */
export function whatWord(c: Pick<PacketCapture, 'side' | 'target'>): string {
  return `${c.side === 'input' ? 'Input' : 'Output'} ${c.target}`;
}

/** The state in a word. */
export function stateWord(c: Pick<PacketCapture, 'state' | 'ended_by'>): string {
  switch (c.state) {
    case 'running':
      return 'Recording';
    case 'done':
      return c.ended_by === 'size' ? 'Done (size limit)' : 'Done';
    case 'stopped':
      return 'Stopped';
    default:
      return 'Failed';
  }
}

/** What the file holds, for the line under a capture. */
export function contentWord(c: Pick<PacketCapture, 'content' | 'format'>): string {
  switch (c.content) {
    case 'udp':
      return 'The real UDP datagrams, with their capture times.';
    case 'ts_in_udp':
      return 'The transport stream as gammity saw it, in synthetic UDP/IP datagrams.';
    case 'ts':
      return 'The transport stream bytes only.';
    default:
      return c.format === 'ts' ? 'The transport stream bytes only.' : 'Nothing was recorded yet.';
  }
}

/** The explanation of a format choice for one kind of input or output. */
export function formatHelp(format: PacketCaptureFormat, type: string | undefined): string {
  if (format === 'ts') return 'A plain transport stream file: play it, or give it to ffprobe or TSDuck.';
  return type === 'udp'
    ? 'A pcap file with the real UDP datagrams and the times they arrived or left. Open it in Wireshark, tcpdump or TSDuck.'
    : 'A pcap file that Wireshark, tcpdump and TSDuck read. This is not a UDP stream, so the transport stream goes in synthetic UDP datagrams.';
}

/** How far a running capture is, 0 to 1, from its start time and length. */
export function progress(c: Pick<PacketCapture, 'state' | 'started_ms' | 'seconds'>, nowMs: number): number {
  if (c.state !== 'running') return 1;
  return Math.max(0, Math.min(1, (nowMs - c.started_ms) / (c.seconds * 1000)));
}

/** The body of `POST /captures`; the length is left out at the default. */
export function startBody(stream: string, side: PacketCaptureSide, target: string, format: PacketCaptureFormat, seconds: number): PacketCaptureStart {
  const body: PacketCaptureStart = { stream, side, target, format };
  if (seconds !== DEFAULT_SECONDS) body.seconds = seconds;
  return body;
}

/** The captures of one stream, optionally of one side, newest first (the server sorts). */
export function ofStream(list: PacketCapture[], stream: string, side?: PacketCaptureSide): PacketCapture[] {
  return list.filter((c) => c.stream === stream && (side === undefined || c.side === side));
}
