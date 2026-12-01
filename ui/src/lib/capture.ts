// Capture devices (V4L2 video and ALSA audio, AD-74): the discovery the device pickers read
// (`GET /capture/devices`, cached for a few seconds) and the words the dashboard uses for them.

import type { AudioDevice, CaptureDevices, CaptureInfo, FrameSize, VideoDevice, VideoFormat } from './api-types';
import { api } from './api';
import type { Choice } from './form/SearchableSelect.svelte';

const CACHE_MS = 5_000;
let cache: { at: number; data: Promise<CaptureDevices> } | null = null;

/** The devices of this host. The listing opens every free device, so it is asked at most every few seconds. */
export function loadCaptureDevices(force = false): Promise<CaptureDevices> {
  if (!force && cache && Date.now() - cache.at < CACHE_MS) return cache.data;
  const data = api.get<CaptureDevices>('/capture/devices');
  cache = { at: Date.now(), data };
  // A failed listing is not kept: the next ask tries again.
  data.catch(() => {
    if (cache?.data === data) cache = null;
  });
  return data;
}

/** The frame rates the picker offers: the device listing has none (ffmpeg does not list them). */
export const COMMON_FPS = [15, 24, 25, 30, 50, 60];

/** The path to put in `video_device`: a stable by-id name when the device has one. */
export const videoPath = (d: VideoDevice): string => d.by_id[0] ?? d.by_path[0] ?? d.path;

/** The formats of a device that the config has a setting for, raw ones last (they need the most bandwidth). */
export function formatsOf(d: VideoDevice): VideoFormat[] {
  const usable = d.formats.filter((f) => f.config_format);
  return [...usable.filter((f) => f.kind === 'compressed'), ...usable.filter((f) => f.kind !== 'compressed')];
}

export const sizeText = (s: Pick<FrameSize, 'width' | 'height'>): string => `${s.width}x${s.height}`;

/** The sizes a format offers, largest first. */
export function sizesOf(f: VideoFormat | undefined): FrameSize[] {
  return [...(f?.sizes ?? [])].sort((a, b) => b.width * b.height - a.width * a.height || b.width - a.width);
}

/** What the picker puts in `format` for a device, to start from: the picture the device sends best. */
export function suggestedFormat(d: VideoDevice): VideoFormat | undefined {
  const fs = formatsOf(d);
  return fs.find((f) => f.config_format === 'h264') ?? fs.find((f) => f.config_format === 'mjpeg') ?? fs[0];
}

/** A device in one line for a list: its name, where it sits and what holds it. */
export function deviceDetail(d: VideoDevice): string {
  return [d.bus, d.driver, d.in_use_by ? `in use by ${d.in_use_by}` : undefined].filter(Boolean).join(' · ');
}

/** The options of the video device field: by-id names where there are any. */
export function videoChoices(devices: CaptureDevices | null, query: string): Choice[] {
  const q = query.trim().toLowerCase();
  return (devices?.video ?? [])
    .map((d) => ({ value: videoPath(d), detail: [d.name, deviceDetail(d)].filter(Boolean).join(' · ') }))
    .filter((o) => q === '' || `${o.value} ${o.detail}`.toLowerCase().includes(q));
}

/** The options of the ALSA device field. */
export function audioChoices(devices: CaptureDevices | null, query: string): Choice[] {
  const q = query.trim().toLowerCase();
  return (devices?.audio ?? [])
    .map((a: AudioDevice) => ({ value: a.name, detail: [a.description, a.in_use_by ? `in use by ${a.in_use_by}` : undefined].filter(Boolean).join(' · ') }))
    .filter((o) => q === '' || `${o.value} ${o.detail}`.toLowerCase().includes(q));
}

/** The state of a capture input in words. */
export function captureStateWord(state: string): string {
  switch (state) {
    case 'waiting_for_device':
      return 'Waiting for the device';
    case 'idle':
      return 'Idle (no viewer, device not opened)';
    case 'running':
      return 'Capturing';
    case 'starting':
      return 'Starting';
    case 'backoff':
      return 'Restarting';
    case 'queued':
      return 'Queued';
    case 'failed':
      return 'Cannot run';
    case 'unavailable':
      return 'ffmpeg missing';
    case 'disabled':
      return 'Off';
    default:
      return state;
  }
}

/** The negotiated format in one line: `mjpeg 1920x1080 30 fps`. */
export function negotiatedText(c: CaptureInfo): string {
  const v = c.video;
  if (!v) return '';
  const size = v.width && v.height ? `${v.width}x${v.height}` : '';
  const fps = v.fps ? `${Number.isInteger(v.fps) ? v.fps : v.fps.toFixed(2)} fps` : '';
  return [v.format, size, fps].filter(Boolean).join(' ');
}

/** The sound format in one line: `48000 Hz stereo`. */
export function audioText(c: CaptureInfo): string {
  const a = c.audio;
  if (!a) return '';
  const channels = a.channels === 1 ? 'mono' : a.channels === 2 ? 'stereo' : a.channels ? `${a.channels} channels` : '';
  return [a.sample_rate ? `${a.sample_rate} Hz` : '', channels].filter(Boolean).join(' ');
}
