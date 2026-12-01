// What the state of an archive is called, and what an operator can do about it (shown on the
// Overview panel of a stream and on its Archive tab).
import type { DvrState } from './api-types';

export const DVR_STATES: Record<DvrState, { label: string; tone: 'ok' | 'warn' | 'bad' | 'idle'; advice?: string }> = {
  recording: { label: 'Recording', tone: 'ok' },
  disk_full: {
    label: 'Disk full',
    tone: 'bad',
    advice: 'Recording has stopped and is retried every 10 seconds. Free space on the archive disk, or set the archive to delete the oldest recordings when the disk is full.',
  },
  error: { label: 'Error', tone: 'bad', advice: 'The archive cannot be written. Recording is retried every 10 seconds.' },
  paused: { label: 'Paused', tone: 'warn', advice: 'Not recording: the stream is off air, or the disk is full and the archive is set to pause then.' },
  disabled: { label: 'Not recording', tone: 'idle' },
  starting: { label: 'Starting', tone: 'idle', advice: 'The recorder is starting; the archives are being recovered.' },
};

/** The limits of a stream's `dvr` section that the pages need (defaults as the server's), by stream id. */
export function dvrConfigOf(config: unknown, stream: string): { max_clip_h: number; max_event_h: number } {
  const streams = (config as { streams?: { id?: string; dvr?: { max_clip_h?: number; max_event_h?: number } }[] } | null)?.streams ?? [];
  const dvr = streams.find((s) => s.id === stream)?.dvr;
  return { max_clip_h: dvr?.max_clip_h ?? 6, max_event_h: dvr?.max_event_h ?? 6 };
}
