// Number and time formatting for the dashboard (Dutch notation: comma as decimal separator).

const nl = (digits: number) =>
  new Intl.NumberFormat('nl-NL', { minimumFractionDigits: digits, maximumFractionDigits: digits });
const f0 = nl(0);
const f1 = nl(1);
const f2 = nl(2);

/** Bits per second as "4,20 Mbit/s". */
export function bitrate(bps: number): string {
  if (bps >= 1e9) return `${f2.format(bps / 1e9)} Gbit/s`;
  if (bps >= 1e6) return `${f2.format(bps / 1e6)} Mbit/s`;
  if (bps >= 1e3) return `${f0.format(bps / 1e3)} kbit/s`;
  return `${f0.format(bps)} bit/s`;
}

/** Bytes as "12,3 MB" (binary units, written the usual way). */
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

/** Seconds as "3d 4u 12m" / "4u 12m" / "12m 5s". */
export function duration(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d}d ${h}u ${m}m`;
  if (h > 0) return `${h}u ${m}m`;
  if (m > 0) return `${m}m ${s % 60}s`;
  return `${s}s`;
}

const timeFormat = new Intl.DateTimeFormat('nl-NL', {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
});
const dateTimeFormat = new Intl.DateTimeFormat('nl-NL', {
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
