// Shared helpers of the DVB pages: names of delivery systems and states, signal figures as text,
// service types, and which streams read from an adapter.

import type { AdapterRunState, AdapterSignal, AdapterStatusInfo } from './api-types';
import { slugId } from './ids';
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
  /** Tint of the lamp background. */
  tint: string;
  shape: 'dot' | 'ring' | 'dashed' | 'square' | 'dash';
  /** Counts as a problem (sorts first, tints the row). */
  bad: boolean;
}

export const STATE_META: Record<AdapterRunState, StateMeta> = {
  locked: { label: 'Locked', color: 'var(--onair)', tint: 'var(--onair-tint)', shape: 'dot', bad: false },
  tuning: { label: 'Tuning', color: 'var(--wait)', tint: 'var(--wait-tint)', shape: 'ring', bad: false },
  scanning: { label: 'Scanning', color: 'var(--wait)', tint: 'var(--wait-tint)', shape: 'dashed', bad: false },
  no_lock: { label: 'No lock', color: 'var(--alarm)', tint: 'var(--alarm-tint)', shape: 'square', bad: true },
  error: { label: 'Error', color: 'var(--alarm)', tint: 'var(--alarm-tint)', shape: 'square', bad: true },
  no_device: { label: 'No device', color: 'var(--alarm)', tint: 'var(--alarm-tint)', shape: 'square', bad: true },
  disabled: { label: 'Disabled', color: 'var(--off)', tint: 'var(--off-tint)', shape: 'dash', bad: false },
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

/**
 * Full scale of the C/N meter in dB: a satellite link is healthy around 12 dB, a terrestrial one
 * around 20 and a cable network (256-QAM) above 30.
 */
function snrFull(system: string | undefined): number {
  if (system === 'dvbs' || system === 'dvbs2') return 20;
  if (system?.startsWith('dvbc')) return 40;
  return 30;
}

/** Fill of a meter, 0 to 1, for a signal-to-noise figure, or null when unknown. */
export function snrFraction(s: AdapterSignal | null | undefined, system?: string): number | null {
  if (s?.snr_db != null) return Math.max(0, Math.min(1, s.snr_db / snrFull(system)));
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
export const slug = slugId;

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

// ---------------------------------------------------------------------------------------------
// Tuning in operator words

type Obj = Record<string, unknown>;

/** The delivery systems an adapter can be set to, in the order of the system switch. */
export const TUNE_SYSTEMS: { key: string; short: string; label: string }[] = [
  { key: 'dvbs', short: 'S', label: 'DVB-S' },
  { key: 'dvbs2', short: 'S2', label: 'DVB-S2' },
  { key: 'dvbt', short: 'T', label: 'DVB-T' },
  { key: 'dvbt2', short: 'T2', label: 'DVB-T2' },
  { key: 'dvbc', short: 'C', label: 'DVB-C' },
];

/** The device reports `dvbc_annex_a` and the like; the tune key is `dvbc`. */
export function tuneSystemOf(deviceSystem: string): string {
  return deviceSystem.startsWith('dvbc') ? 'dvbc' : deviceSystem;
}

const MOD_LABEL: Record<string, string> = {
  auto: 'Auto',
  qpsk: 'QPSK',
  '8psk': '8PSK',
  '16apsk': '16APSK',
  '32apsk': '32APSK',
  qam16: '16-QAM',
  qam32: '32-QAM',
  qam64: '64-QAM',
  qam128: '128-QAM',
  qam256: '256-QAM',
};

export function modulationLabel(m: string): string {
  return MOD_LABEL[m] ?? m;
}

/** The modulations a system offers; null when the system has no modulation setting (DVB-S). */
export function modulationsOf(system: string): string[] | null {
  switch (system) {
    case 'dvbs2':
      return ['auto', 'qpsk', '8psk', '16apsk', '32apsk'];
    case 'dvbc':
      return ['auto', 'qam16', 'qam32', 'qam64', 'qam128', 'qam256'];
    case 'dvbt':
      return ['auto', 'qpsk', 'qam16', 'qam64'];
    case 'dvbt2':
      return ['auto', 'qpsk', 'qam16', 'qam64', 'qam256'];
    default:
      return null;
  }
}

export const POLARIZATION_CHOICES: { key: string; label: string }[] = [
  { key: 'h', label: 'Horizontal' },
  { key: 'v', label: 'Vertical' },
  { key: 'l', label: 'Circular left' },
  { key: 'r', label: 'Circular right' },
];

const START: Record<string, Obj> = {
  dvbs: { system: 'dvbs', frequency_mhz: 11778, polarization: 'v', symbol_rate: 27500 },
  dvbs2: { system: 'dvbs2', frequency_mhz: 11778, polarization: 'v', symbol_rate: 27500 },
  dvbt: { system: 'dvbt', frequency_mhz: 498, bandwidth_mhz: 8 },
  dvbt2: { system: 'dvbt2', frequency_mhz: 498, bandwidth_mhz: 8 },
  dvbc: { system: 'dvbc', frequency_mhz: 346, symbol_rate: 6875 },
};

const family = (system: unknown) => (system === 'dvbs' || system === 'dvbs2' ? 'sat' : system === 'dvbt' || system === 'dvbt2' ? 'terr' : 'cable');

/**
 * The tuning to start from after the delivery system was switched: the settings of the new
 * system, with the frequency (and for satellite the polarization and symbol rate) kept when the
 * old and new system are of the same kind.
 */
export function tuneDefaults(system: string, prev?: Obj): Obj {
  const out: Obj = { ...(START[system] ?? { system, frequency_mhz: 0 }) };
  if (prev && family(prev.system) === family(system)) {
    if (typeof prev.frequency_mhz === 'number') out.frequency_mhz = prev.frequency_mhz;
    if (family(system) === 'sat') {
      if (prev.polarization !== undefined) out.polarization = prev.polarization;
      if (typeof prev.symbol_rate === 'number') out.symbol_rate = prev.symbol_rate;
    }
    if (family(system) === 'terr' && prev.bandwidth_mhz !== undefined) out.bandwidth_mhz = prev.bandwidth_mhz;
  }
  return out;
}

const mhzFmt = new Intl.NumberFormat('en-GB', { maximumFractionDigits: 3, useGrouping: false });

/**
 * A tuning as the parts of one line, in the words of the transponder list: "DVB-S2", "11778 MHz V",
 * "27500 kS/s", "8PSK". Settings that are not set (or are automatic) are left out.
 */
export function tuneParts(tune: Obj | null | undefined): string[] {
  if (!tune || typeof tune.system !== 'string') return [];
  const system = tune.system;
  const out = [systemLabel(system)];
  if (typeof tune.frequency_mhz === 'number') {
    const pol = typeof tune.polarization === 'string' ? ` ${tune.polarization.toUpperCase()}` : '';
    out.push(`${mhzFmt.format(tune.frequency_mhz)} MHz${pol}`);
  }
  if (typeof tune.symbol_rate === 'number') out.push(`${tune.symbol_rate} kS/s`);
  if (typeof tune.bandwidth_mhz === 'number') out.push(`${tune.bandwidth_mhz} MHz wide`);
  if (system === 'dvbt2' && typeof tune.plp_id === 'number') out.push(`PLP ${tune.plp_id}`);
  if (typeof tune.modulation === 'string' && tune.modulation !== 'auto') out.push(modulationLabel(tune.modulation));
  return out;
}

interface CfgAdapter {
  id?: string;
  tune?: Obj;
  lnb?: Obj;
  diseqc?: Obj;
  type?: string;
}

const cfgAdapter = (id: string): CfgAdapter | undefined =>
  (live.configRaw as { adapters?: CfgAdapter[] } | null)?.adapters?.find((a) => a.id === id);

/** The `tune` of an adapter in the running config (its modulation and the like), or null. */
export function tuneOf(adapterId: string): Obj | null {
  return cfgAdapter(adapterId)?.tune ?? null;
}

/** The LNB and switch of a satellite adapter as one line ("Universal LNB, DiSEqC port 1"), or null. */
export function lnbSummary(adapterId: string): string | null {
  const a = cfgAdapter(adapterId);
  if (!a || !isSatellite(a.tune?.system as string | undefined)) return null;
  return lnbLine(a.lnb, a.diseqc);
}

export function lnbLine(lnb: Obj | null | undefined, diseqc: Obj | null | undefined): string {
  const type = (lnb?.type as string | undefined) ?? 'universal';
  const parts: string[] = [];
  if (lnb?.unicable) parts.push('Unicable');
  else if (type === 'c_band') parts.push('C-band LNB');
  else if (type === 'single') parts.push(`Single LNB${typeof lnb?.lof1 === 'number' ? ` (${lnb.lof1} MHz)` : ''}`);
  else parts.push('Universal LNB');
  if (diseqc) {
    const ports: string[] = [];
    if (typeof diseqc.committed === 'number') ports.push(`port ${diseqc.committed}`);
    if (typeof diseqc.uncommitted === 'number') ports.push(`uncommitted ${diseqc.uncommitted}`);
    if (typeof diseqc.tone_burst === 'string') ports.push(`tone burst ${diseqc.tone_burst}`);
    if (Array.isArray(diseqc.raw) && diseqc.raw.length > 0) ports.push('raw commands');
    if (ports.length > 0) parts.push(`DiSEqC ${ports.join(', ')}`);
  }
  return parts.join(', ');
}

// ---------------------------------------------------------------------------------------------
// One cause per adapter

const clockFmt = new Intl.DateTimeFormat('en-GB', { hour: '2-digit', minute: '2-digit', hour12: false });

/**
 * The one line that says why an adapter needs attention and what to do, or null when it does not.
 * The raw driver error (if any) leads and the advice follows; nothing is repeated.
 */
export function causeOf(status: AdapterStatusInfo, system: string): string | null {
  const error = (status.error ?? '').trim();
  if (/EACCES|permission denied/i.test(error)) {
    return 'gammity may not open the device. Add the service user to the video group and restart gammity.';
  }
  const since = clockFmt.format(new Date(status.since_ms));
  const sentence = (t: string) => (/[.!?]$/.test(t) ? t : `${t}.`);
  const cap = (t: string) => t.charAt(0).toUpperCase() + t.slice(1);
  switch (status.state) {
    case 'no_lock': {
      const where = isSatellite(system) ? 'the dish, the LNB and the cable' : 'the antenna or cable';
      return `No lock since ${since}. Check ${where}, then the tuning.`;
    }
    case 'no_device':
      return `${error && !/not found/i.test(error) ? `${sentence(cap(error))} ` : 'Device not found. '}Check that the card is connected and its driver is loaded.`;
    case 'error':
      return error ? `${sentence(cap(error))} Restart the adapter; if it returns, check the log.` : 'The adapter stopped. Restart it; if it returns, check the log.';
    default:
      return null;
  }
}

/** The adapter had lock at some time since gammity started: only then are charts worth drawing. */
export function everLocked(samples: { snr_db?: number | null; snr_pct?: number | null }[], events: { kind: string }[]): boolean {
  return events.some((e) => e.kind === 'lock') || samples.some((s) => (s.snr_db ?? 0) > 0 || (s.snr_pct ?? 0) > 0);
}

/** Colour of the C/N bar by its margin: comfortable, thin or poor for the delivery system. */
export function snrTone(s: AdapterSignal | null | undefined, system?: string): 'ok' | 'warn' | 'bad' {
  if (!s || !s.lock) return 'bad';
  const f = snrFraction(s, system);
  if (f === null) return 'ok';
  return f >= 0.5 ? 'ok' : f >= 0.3 ? 'warn' : 'bad';
}

/** Colour band of the signal meter: red without lock, amber with uncorrected blocks or a high BER. */
export function signalTone(s: AdapterSignal | null | undefined): 'ok' | 'warn' | 'bad' {
  if (!s || !s.lock) return 'bad';
  if ((s.unc ?? 0) > 0 || (s.ber ?? 0) > 1e-4) return 'warn';
  return 'ok';
}
