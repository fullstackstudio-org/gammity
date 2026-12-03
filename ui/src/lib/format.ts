// Number and time formatting for the dashboard (English notation).

const nl = (digits: number) =>
  new Intl.NumberFormat('en-GB', { minimumFractionDigits: digits, maximumFractionDigits: digits });
const f0 = nl(0);
const f1 = nl(1);
const f2 = nl(2);

/** Bits per second as "4.20 Mbit/s". */
export function bitrate(bps: number): string {
  if (bps >= 1e9) return `${f2.format(bps / 1e9)} Gbit/s`;
  if (bps >= 1e6) return `${f2.format(bps / 1e6)} Mbit/s`;
  if (bps >= 1e3) return `${f0.format(bps / 1e3)} kbit/s`;
  return `${f0.format(bps)} bit/s`;
}

/** A bit rate split in number and unit, for big figures: `{ value: "4.2", unit: "Mbit/s" }`. */
export function bitrateParts(bps: number): { value: string; unit: string } {
  if (bps >= 1e9) return { value: f2.format(bps / 1e9), unit: 'Gbit/s' };
  if (bps >= 1e6) return { value: bps >= 1e8 ? f0.format(bps / 1e6) : f1.format(bps / 1e6), unit: 'Mbit/s' };
  if (bps >= 1e3) return { value: f0.format(bps / 1e3), unit: 'kbit/s' };
  return { value: f0.format(bps), unit: 'bit/s' };
}

/** Bytes as "12.3 MB" (binary units, written the usual way). */
export function bytes(n: number): string {
  const units = ['B', 'kB', 'MB', 'GB', 'TB'];
  let value = n;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${unit === 0 ? f0.format(value) : f1.format(value)} ${units[unit]}`;
}

/** Bytes per second as bit rate. */
export function byteRate(bytesPerSecond: number): string {
  return bitrate(bytesPerSecond * 8);
}

export function int(n: number): string {
  return f0.format(n);
}

export function percent(n: number | null | undefined): string {
  return n == null ? '–' : `${f0.format(n)}%`;
}

/**
 * A time span for people: "12 s", "4 min", "3 h 12 min", "50 d 1 h". Two units at most; a zero
 * second unit is left out ("3 h", "50 d").
 */
export function duration(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  if (s < 60) return `${s} s`;
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return h > 0 ? `${d} d ${h} h` : `${d} d`;
  if (h > 0) return m > 0 ? `${h} h ${m} min` : `${h} h`;
  return `${m} min`;
}

const timeFormat = new Intl.DateTimeFormat('en-GB', {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
});
const dateTimeFormat = new Intl.DateTimeFormat('en-GB', {
  day: '2-digit',
  month: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
});

/** Unix milliseconds as "14:03:07". */
export function clock(ms: number): string {
  return timeFormat.format(new Date(ms));
}

export function dateTime(ms: number): string {
  return dateTimeFormat.format(new Date(ms));
}

export function hex(pid: number): string {
  return `0x${pid.toString(16).toUpperCase().padStart(4, '0')}`;
}

export function shortRevision(revision: string): string {
  return revision.slice(0, 8);
}

/** Server uptime; reads like any other time span. */
export const uptime = duration;

const hmFormat = new Intl.DateTimeFormat('en-GB', { hour: '2-digit', minute: '2-digit', hour12: false });

/** Unix milliseconds as "14:03". */
export function clockShort(ms: number): string {
  return hmFormat.format(new Date(ms));
}

/** First letter in upper case ("no signal" becomes "No signal"). */
export function capital(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}


const dayFormat = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'long' });
const dayYearFormat = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'long', year: 'numeric' });

/** Unix milliseconds as "14:40 today", "14:40 yesterday" or "3 December, 14:40". */
export function whenText(ms: number, now: number = Date.now()): string {
  const d = new Date(ms);
  const n = new Date(now);
  const startOf = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((startOf(n) - startOf(d)) / 86_400_000);
  const hm = clockShort(ms);
  if (days === 0) return `${hm} today`;
  if (days === 1) return `${hm} yesterday`;
  const day = d.getFullYear() === n.getFullYear() ? dayFormat.format(d) : dayYearFormat.format(d);
  return `${day}, ${hm}`;
}

/** "33 of 247 GB": both in the unit of the total, whole numbers from 10 up. */
export function ofTotal(used: number, total: number): string {
  const units = ['B', 'kB', 'MB', 'GB', 'TB'];
  let unit = 0;
  let t = total;
  while (t >= 1024 && unit < units.length - 1) {
    t /= 1024;
    unit += 1;
  }
  const f = unit === 0 || t >= 10 ? f0 : f1;
  return `${f.format(used / 1024 ** unit)} of ${f.format(t)} ${units[unit]}`;
}
