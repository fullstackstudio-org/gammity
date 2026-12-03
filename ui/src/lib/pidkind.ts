// Colours and names of the broad PID roles, shared by the PID table and the PSI tree.
import type { PidKind } from './api-types';

export const kindColor: Record<PidKind, string> = {
  video: 'var(--kind-video)',
  audio: 'var(--kind-audio)',
  subtitle: 'var(--caution)',
  teletext: 'var(--caution)',
  data: 'var(--muted)',
  psi: 'var(--series2)',
  null: 'var(--line)',
  unknown: 'var(--muted)',
};

export const kindName: Record<PidKind, string> = {
  video: 'Video',
  audio: 'Audio',
  subtitle: 'Subtitles',
  teletext: 'Teletext',
  data: 'Data',
  psi: 'PSI/SI',
  null: 'Null packets',
  unknown: 'Unknown',
};

/** `0x1B` style text for a byte. */
export function hexByte(v: number): string {
  return `0x${v.toString(16).toUpperCase().padStart(2, '0')}`;
}
