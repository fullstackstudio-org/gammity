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

/** The title of an adapter without a name: "DVB-C 290 MHz" from the parts of its tuning. */
export function adapterTitle(name: string | null | undefined, parts: string[], fallback: string): string {
  if (name) return name;
  if (parts.length >= 2) return `${parts[0]} ${parts[1]}`;
  return parts[0] ?? fallback;
}
