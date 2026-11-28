// What the first step of the scan wizard collects, and the request it turns into.

import type { ScanModeName, ScanRequestBody, Tune } from './api-types';

export interface SetupState {
  mode: ScanModeName;
  timeout: number;
  /** The operator agreed to interrupt the streams on the adapter. */
  interrupt: boolean;
  /** Terrestrial and cable: the frequency range of the `list` mode. */
  band: { from: number; to: number; step: number };
  /** Satellite: the transponders of the `list` mode. */
  rows: { frequency_mhz: number | null; polarization: string; symbol_rate: number | null }[];
}

export function defaultSetup(system: string): SetupState {
  const cable = system === 'dvbc';
  return {
    mode: 'current',
    timeout: 15,
    interrupt: false,
    band: cable ? { from: 114, to: 858, step: 8 } : { from: 474, to: 858, step: 8 },
    rows: [{ frequency_mhz: null, polarization: 'v', symbol_rate: 27500 }],
  };
}

/** Why the setup cannot start a scan; empty when it can. */
export function setupProblems(s: SetupState, satellite: boolean): string[] {
  const out: string[] = [];
  if (!Number.isInteger(s.timeout) || s.timeout < 1 || s.timeout > 300) out.push('The wait per transponder is 1 to 300 seconds.');
  if (s.mode === 'list') {
    if (satellite) {
      const ok = s.rows.filter((r) => r.frequency_mhz != null && r.symbol_rate != null);
      if (ok.length === 0) out.push('Add at least one transponder with a frequency and a symbol rate.');
    } else if (!(s.band.from > 0 && s.band.to >= s.band.from && s.band.step > 0)) {
      out.push('The range needs a start, an end that is not lower, and a step above zero.');
    }
  }
  return out;
}

/** The request body for the API; `base` is the tuning of the adapter, the template for everything else. */
export function requestOf(s: SetupState, base: Record<string, unknown>, satellite: boolean): ScanRequestBody {
  const body: ScanRequestBody = { mode: s.mode, timeout_s: s.timeout };
  if (s.mode !== 'current' && s.interrupt) body.interrupt = true;
  if (s.mode === 'list') {
    if (satellite) {
      body.transponders = s.rows
        .filter((r) => r.frequency_mhz != null && r.symbol_rate != null)
        .map(
          (r) => ({ ...base, frequency_mhz: r.frequency_mhz, polarization: r.polarization, symbol_rate: r.symbol_rate }) as unknown as Tune,
        );
    } else {
      body.band = { from_mhz: s.band.from, to_mhz: s.band.to, step_mhz: s.band.step };
    }
  }
  return body;
}
