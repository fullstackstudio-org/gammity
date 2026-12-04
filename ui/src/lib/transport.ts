// The link figures of a transport with retransmission (a RIST input or output), in the operator's
// words: "2 peers", "RTT 12 ms", "recovered 41 / lost 0", "quality 99.8 %".

import type { TransportInfo } from './api-types';
import { bitrate, int } from './format.ts';

export interface TransportFact {
  label: string;
  value: string;
  /** The figure needs attention (packets lost for good, a poor link). */
  bad?: boolean;
  title?: string;
}

/** Round-trip time as "12 ms" ("0.8 ms" below 10 ms); "-" while unknown. */
export function rttText(us: number): string {
  if (!(us > 0)) return '-';
  const ms = us / 1000;
  return `${ms < 10 ? ms.toFixed(1) : Math.round(ms)} ms`;
}

/** Link quality (hundredths of a percent, 10000 = nothing missing or resent) as "99.8 %". */
export function qualityText(hundredths: number): string {
  return `${(hundredths / 100).toFixed(1)} %`;
}

/** "no peer", "1 peer", "2 peers". */
export function peersText(n: number): string {
  return n === 0 ? 'no peer' : `${int(n)} ${n === 1 ? 'peer' : 'peers'}`;
}

/** Below this the link quality is shown as a problem (percent). */
const POOR_QUALITY = 95;

/** The figures to show for one side of the link, in order. */
export function transportFacts(t: TransportInfo, side: 'input' | 'output'): TransportFact[] {
  const facts: TransportFact[] = [
    { label: 'Peers', value: peersText(t.peers), bad: t.peers === 0 },
    { label: 'RTT', value: rttText(t.rtt_us), title: 'Round-trip time to the peer' },
    { label: 'Link rate', value: t.peers > 0 ? bitrate(t.bitrate_bps) : '-', title: 'Bit rate on the wire, retransmissions included' },
  ];
  if (side === 'input') {
    facts.push(
      { label: 'Recovered', value: int(t.recovered), title: `${int(t.missing)} packets went missing; those recovered by a retransmission` },
      { label: 'Lost', value: int(t.lost), bad: t.lost > 0, title: 'Packets not recovered within the buffer' },
    );
  } else {
    facts.push(
      { label: 'Packets', value: int(t.packets), title: 'Data packets sent' },
      { label: 'Resent', value: int(t.retransmitted), title: 'Packets retransmitted on request of the receiver' },
    );
  }
  facts.push({ label: 'Quality', value: qualityText(t.quality_hundredths), bad: t.peers > 0 && t.quality_hundredths / 100 < POOR_QUALITY, title: 'Share of packets of the last second that arrived first time' });
  return facts;
}

/** One line for a row or a tooltip: "2 peers · RTT 12 ms · 8.10 Mbit/s · recovered 41 / lost 0 · quality 99.8 %". */
export function transportLine(t: TransportInfo, side: 'input' | 'output'): string {
  const head = `${peersText(t.peers)} · RTT ${rttText(t.rtt_us)} · ${t.peers > 0 ? bitrate(t.bitrate_bps) : '-'}`;
  return side === 'input'
    ? `${head} · recovered ${int(t.recovered)} / lost ${int(t.lost)} · quality ${qualityText(t.quality_hundredths)}`
    : `${head} · ${int(t.packets)} packets, ${int(t.retransmitted)} resent · quality ${qualityText(t.quality_hundredths)}`;
}
