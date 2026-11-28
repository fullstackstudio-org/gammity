// Shared helpers of the DVB pages: names of delivery systems and states, signal figures as text,
// service types, and which streams read from an adapter.

import type { AdapterRunState, AdapterSignal, AdapterStatusInfo } from './api-types';
import { live } from './live.svelte';

export const SYSTEM_LABEL: Record<string, string> = {
  dvbs: 'DVB-S',
  dvbs2: 'DVB-S2',
  dvbt: 'DVB-T',
  dvbt2: 'DVB-T2',
  dvbc: 'DVB-C',
  dvbc_annex_a: 'DVB-C',
  dvbc_annex_b: 'DVB-C (annex B)',
  dvbc_annex_c: 'DVB-C (annex C)',
};

export function systemLabel(system: string): string {
  return SYSTEM_LABEL[system] ?? system.toUpperCase();
}

/** True for the satellite systems (LNB and DiSEqC apply). */
export function isSatellite(system: string | undefined): boolean {
  return system === 'dvbs' || system === 'dvbs2';
}

export interface StateMeta {
  label: string;
  /** CSS colour variable. */
  color: string;
  shape: 'dot' | 'ring' | 'dashed' | 'square' | 'dash';
  /** Counts as a problem (sorts first, tints the row). */
  bad: boolean;
}

export const STATE_META: Record<AdapterRunState, StateMeta> = {
  locked: { label: 'Locked', color: 'var(--onair)', shape: 'dot', bad: false },
  tuning: { label: 'Tuning', color: 'var(--caution)', shape: 'ring', bad: false },
  scanning: { label: 'Scanning', color: 'var(--accent)', shape: 'dashed', bad: false },
  no_lock: { label: 'No lock', color: 'var(--alarm)', shape: 'square', bad: true },
  error: { label: 'Error', color: 'var(--alarm)', shape: 'square', bad: true },
  no_device: { label: 'No device', color: 'var(--alarm)', shape: 'square', bad: true },
  disabled: { label: 'Off', color: 'var(--idle)', shape: 'dash', bad: false },
};

/** What to do about a state that needs attention; null when there is nothing to fix. */
export function stateAdvice(status: AdapterStatusInfo): string | null {
  const error = status.error ?? '';
  if (/EACCES|permission denied/i.test(error)) {
    return 'gammity is not allowed to open the device. Add the service user to the video group and restart gammity (see docs/dvb.md).';
  }
  switch (status.state) {
    case 'no_lock':
      return 'The frontend cannot lock. Check the cable and the antenna or dish, and the frequency, polarization and symbol rate.';
    case 'no_device':
      return 'The device was not found. Check that the card or USB tuner is connected and that its driver is loaded.';
    case 'error':
      return 'The adapter stopped with an error. Restart it; if it comes back, check the log.';
    default:
      return null;
  }
}

const f0 = new Intl.NumberFormat('en-GB', { maximumFractionDigits: 0 });
const f1 = new Intl.NumberFormat('en-GB', { minimumFractionDigits: 1, maximumFractionDigits: 1 });

/** SNR as dB, or percent when the driver reports only that; a dash when it reports neither. */
export function snrText(s: { snr_db?: number | null; snr_pct?: number | null } | null | undefined): string {
  if (s?.snr_db != null) return `${f1.format(s.snr_db)} dB`;
  if (s?.snr_pct != null) return `${f0.format(s.snr_pct)}%`;
  return '-';
}

/** Signal strength as dBm or percent. */
export function signalText(s: { signal_dbm?: number | null; signal_pct?: number | null } | null | undefined): string {
  if (s?.signal_dbm != null) return `${f1.format(s.signal_dbm)} dBm`;
  if (s?.signal_pct != null) return `${f0.format(s.signal_pct)}%`;
  return '-';
}

/** Bit error rate in scientific notation ("1.2e-7"); "0" when there were no errors. */
export function berText(ber: number | null | undefined): string {
  if (ber == null) return '-';
  if (ber === 0) return '0';
  return ber.toExponential(1);
}

/** Fill of a meter, 0 to 1, for a signal-to-noise figure (30 dB is full), or null when unknown. */
export function snrFraction(s: AdapterSignal | null | undefined): number | null {
  if (s?.snr_db != null) return Math.max(0, Math.min(1, s.snr_db / 30));
  if (s?.snr_pct != null) return Math.max(0, Math.min(1, s.snr_pct / 100));
  return null;
}

/** Fill of a meter for the signal strength (dBm from -100 to -20, or percent), or null when unknown. */
export function signalFraction(s: AdapterSignal | null | undefined): number | null {
  if (s?.signal_pct != null) return Math.max(0, Math.min(1, s.signal_pct / 100));
  if (s?.signal_dbm != null) return Math.max(0, Math.min(1, (s.signal_dbm + 100) / 80));
  return null;
}

/** Name of a DVB `service_type` (EN 300 468 table 87). */
export function serviceTypeLabel(type: number | null | undefined): string {
  switch (type) {
    case 0x01:
      return 'TV';
    case 0x02:
      return 'Radio';
    case 0x03:
      return 'Teletext';
    case 0x0a:
      return 'Radio (AAC)';
    case 0x0c:
      return 'Data';
    case 0x11:
      return 'TV (MPEG-2 HD)';
    case 0x16:
      return 'TV (AVC SD)';
    case 0x17:
    case 0x18:
      return 'TV (NVOD)';
    case 0x19:
      return 'TV (AVC HD)';
    case 0x1f:
      return 'TV (HEVC)';
    case 0x20:
      return 'TV (UHD)';
    case undefined:
    case null:
      return 'Unknown';
    default:
      return `Type 0x${type.toString(16).toUpperCase().padStart(2, '0')}`;
  }
}

/** A service id made of letters, digits and dashes, for suggestions. */
export function slug(text: string): string {
  return text
    .toLowerCase()
    .normalize('NFKD')
    .replace(/[^\x20-\x7e]/g, '')
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
}

export interface AdapterUse {
  stream: string;
  streamName: string;
  input: string;
  pnr: number | null;
}

/** The stream inputs that read from an adapter, from the running config. */
export function usesOf(adapterId: string): AdapterUse[] {
  const out: AdapterUse[] = [];
  for (const [id, cfg] of Object.entries(live.streamConfig)) {
    for (const input of cfg.inputs) {
      if (input.type === 'dvb' && input.adapter === adapterId) {
        out.push({ stream: id, streamName: cfg.name ?? id, input: input.id, pnr: typeof input.pnr === 'number' ? input.pnr : null });
      }
    }
  }
  return out;
}

/** The device nodes of an adapter, for display. */
export function devicePath(adapter: number, frontend: number): string {
  return `/dev/dvb/adapter${adapter}/frontend${frontend}`;
}
