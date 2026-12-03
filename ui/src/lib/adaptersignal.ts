// What the adapter list shows about a tuner's errors and traffic, worked out from the polls.
//
// The status gives uncorrected blocks twice: `unc` (in the last interval) and `unc_total` (a raw
// counter of the driver, often 16 bit: it sticks at 65535 or wraps). Only the first says whether
// errors are happening now, so the list shows it as a rate, and colours it only while it is above
// zero. A counter that merely sits at its limit is no alarm.
//
// No imports: the unit tests load this file directly.

export interface SignalErrors {
  ber?: number | null;
  unc?: number | null;
  unc_total?: number | null;
}

/** What the list keeps per adapter between two polls. */
export interface Trend {
  /** Bit rate samples, oldest first. */
  bps: number[];
  /** `unc_total` of the previous poll, to work out a rate when the server sends no `unc`. */
  uncPrev: number | null;
  /** Uncorrected blocks in the last interval; null when neither value is reported. */
  uncRate: number | null;
}

/** Uncorrected blocks in the last interval: the server's `unc`, else the step of the raw counter. */
export function uncRate(signal: SignalErrors | null | undefined, prevTotal: number | null): number | null {
  if (!signal) return null;
  if (signal.unc != null) return Math.max(0, signal.unc);
  if (signal.unc_total != null && prevTotal != null) {
    // A counter that went down was reset or wrapped: that is not a burst of errors.
    return signal.unc_total >= prevTotal ? signal.unc_total - prevTotal : 0;
  }
  return null;
}

/** The next trend after a poll. `keep` is the number of bit rate samples kept. */
export function nextTrend(prev: Trend | undefined, signal: SignalErrors | null | undefined, bps: number | null, keep = 60): Trend {
  const before = prev?.bps ?? [];
  const bpsList = bps == null ? before : [...before, bps].slice(-keep);
  return {
    bps: bpsList,
    uncPrev: signal?.unc_total ?? prev?.uncPrev ?? null,
    uncRate: uncRate(signal, prev?.uncPrev ?? null),
  };
}

/** A counter that sits at the limit of 16 or 32 bits has stopped counting. */
export function counterSaturated(total: number | null | undefined): boolean {
  return total === 0xffff || total === 0xffffffff;
}

const n0 = new Intl.NumberFormat('en-GB', { maximumFractionDigits: 0 });

/** Tooltip of the error line: the raw counter, with a word on it when it has stopped counting. */
export function uncTotalNote(total: number | null | undefined): string | undefined {
  if (total == null) return undefined;
  return counterSaturated(total)
    ? `Uncorrected blocks since the adapter started: ${n0.format(total)} (the driver counter is full, so only new errors are shown)`
    : `Uncorrected blocks since the adapter started: ${n0.format(total)}`;
}

/**
 * A name that only restates a tuning ("290 MHz", "DVB-C 290 MHz", "11778 V 27500"). Such a name was
 * made from the tuning when the adapter was added and does not follow a retune, so it is not shown
 * as a name: the live tuning is.
 */
export function isTuneName(name: string): boolean {
  const n = name.trim();
  const terr = /^(?:dvb-?\w+\s+)?\d+(?:[.,]\d+)?\s*mhz(?:\s+[hvlr])?(?:\s+\d+(?:\s*ks\/s)?)?(?:\s+\d*-?(?:qam|psk|apsk)\w*)?$/i;
  const sat = /^(?:dvb-?\w+\s+)?\d{4,5}(?:[.,]\d+)?\s+[hvlr](?:\s+\d+)?$/i;
  return terr.test(n) || sat.test(n);
}

/** The title of an adapter: its name when it is a real one, else "DVB-C 362 MHz" from its current tuning. */
export function adapterTitle(name: string | null | undefined, parts: string[], fallback: string): string {
  if (name && !isTuneName(name)) return name;
  if (parts.length >= 2) return `${parts[0]} ${parts[1]}`;
  if (name) return name;
  return parts[0] ?? fallback;
}

/** Uncorrected blocks summed over samples (the history of the page); null when no sample reports them. */
export function uncSum(samples: { unc?: number | null }[]): number | null {
  let seen = false;
  let sum = 0;
  for (const s of samples) {
    if (s.unc != null) {
      seen = true;
      sum += Math.max(0, s.unc);
    }
  }
  return seen ? sum : null;
}

/** Short names of the delivery systems a tuner supports, for chips: "T", "T2", "C", "S2". */
export function systemChips(systems: string[]): string[] {
  const out: string[] = [];
  for (const s of systems) {
    const short = s === 'dvbc_annex_b' ? 'C (B)' : s === 'dvbc_annex_c' ? 'C (C)' : s.startsWith('dvbc') ? 'C' : s === 'dvbt2' ? 'T2' : s === 'dvbt' ? 'T' : s === 'dvbs2' ? 'S2' : s === 'dvbs' ? 'S' : s === 'isdbt' ? 'ISDB-T' : s.toUpperCase();
    if (!out.includes(short)) out.push(short);
  }
  return out;
}

/** The model of a tuner from its driver name: "TBS 6209" from "Turbosight TBS 6209 (Octa DVB-T/T2/C/C2/ISDB-T)". */
export function deviceModel(name: string): string {
  const base = name.replace(/\s*\(.*\)\s*$/, '').trim();
  const model = base.replace(/^(turbosight|tbs\s+technologies|digital devices|hauppauge|technotrend|dvbsky)\s+/i, '').trim();
  return model || name;
}
