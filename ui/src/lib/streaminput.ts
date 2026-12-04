// The active input of a stream in the operator's words, for the stream list and the Overview:
// "DVB a1, pnr 101", "UDP 239.1.1.1:5000", "File news.ts", "Transcode news, hd".

import type { StreamRow } from './api-types';
import { live } from './live.svelte';
import { targetOf, type CfgInput } from './streamcfg';

const str = (v: unknown) => (typeof v === 'string' ? v : '');

const KINDS: Record<string, string> = {
  dvb: 'DVB',
  udp: 'UDP',
  rtp: 'RTP',
  srt: 'SRT',
  rist: 'RIST',
  http: 'HTTP',
  https: 'HTTP',
  hls: 'HLS',
  rtsp: 'RTSP',
  rtmp: 'RTMP',
  file: 'File',
  pcap: 'Capture file',
  capture: 'Capture',
  transcode: 'Transcode',
  http_ts: 'HTTP-TS',
  link: 'Link',
};

/** The type of an input as a word ("File", "DVB"). */
export function kindWord(type: string): string {
  return KINDS[type] ?? type.charAt(0).toUpperCase() + type.slice(1);
}

/** The input of the row that is on air (or the first one when none is), in words; null without inputs. */
export function inputWords(row: StreamRow): { text: string; title: string } | null {
  const cfg = live.streamConfig[row.id];
  const input: CfgInput | undefined =
    cfg?.inputs.find((i) => i.id === row.active_input?.id) ?? (row.active_input ? undefined : cfg?.inputs[0]);
  if (!input) return row.active_input ? { text: row.active_input.id, title: row.active_input.id } : null;
  const kind = kindWord(input.type);
  const target = targetOf(input);
  let detail = '';
  switch (input.type) {
    case 'dvb':
      detail = [str(input.adapter), typeof input.pnr === 'number' ? `pnr ${input.pnr}` : ''].filter(Boolean).join(', ');
      break;
    case 'file':
    case 'pcap':
      detail = target.split('/').pop() ?? target;
      break;
    case 'transcode':
      detail = [str(input.transcoder), str(input.rendition)].filter(Boolean).join(', ');
      break;
    case 'capture':
      detail = (str(input.video_device).split('/').pop() ?? '') || target;
      break;
    default:
      if (target && target.toLowerCase() !== input.type) detail = target.replace(/^(udp|rtp):\/\//, '').replace(/^srt /, '');
      else detail = str(input.upstream) || str(input.url) || str(input.address);
  }
  return { text: detail ? `${kind} ${detail}` : kind, title: `${kind} ${target} (input ${input.id})` };
}
