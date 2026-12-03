// Countries of client addresses (GeoIP, see docs/geoip.md): ISO 3166-1 alpha-2 codes from the
// server, shown as a flag and the code, with the name on hover.
//
// No imports: unit tests load this file directly.

/** Whether `code` can be a country code from the server (two upper case letters). */
export function isCountry(code: string | null | undefined): code is string {
  return typeof code === 'string' && /^[A-Z]{2}$/.test(code);
}

/** The flag emoji of a country code: two regional indicator letters. Empty for anything else. */
export function flag(code: string | null | undefined): string {
  if (!isCountry(code)) return '';
  return String.fromCodePoint(...[...code].map((c) => 0x1f1e6 + c.charCodeAt(0) - 65));
}

/** The English name of a country ("Netherlands"); the code itself when the browser does not know it. */
export function countryName(code: string): string {
  try {
    return new Intl.DisplayNames(['en'], { type: 'region' }).of(code) ?? code;
  } catch {
    return code;
  }
}

/** "🇳🇱 NL": the flag and the code, as shown in the lists. */
export function countryLabel(code: string | null | undefined): string {
  return isCountry(code) ? `${flag(code)} ${code}` : '';
}

/** One country of the viewers-by-country list. */
export interface CountryShare {
  code: string;
  n: number;
}

/**
 * Viewers per country: the finished sessions of a summary grouped by country, plus the sessions
 * that are open now, biggest first. Sessions without a country are left out (and counted apart).
 */
export function countryShares(
  rows: { country?: string | null; sessions: number }[],
  open: Iterable<string | null | undefined>,
): { shares: CountryShare[]; unknown: number } {
  const all = new Map<string, number>();
  let unknown = 0;
  for (const r of rows) {
    if (isCountry(r.country)) all.set(r.country, (all.get(r.country) ?? 0) + r.sessions);
    else unknown += r.sessions;
  }
  for (const code of open) {
    if (isCountry(code)) all.set(code, (all.get(code) ?? 0) + 1);
    else unknown += 1;
  }
  const shares = [...all.entries()].map(([code, n]) => ({ code, n })).sort((a, b) => b.n - a.n || a.code.localeCompare(b.code));
  return { shares, unknown };
}

/** True for an address that is never on the public internet (private, loopback, link-local, ULA). */
export function isPrivateAddress(addr: string | null | undefined): boolean {
  const a = (addr ?? '').trim().replace(/^\[|\](:\d+)?$/g, '').replace(/^::ffff:/i, '').toLowerCase();
  if (!a) return false;
  const v4 = a.replace(/:\d+$/, '').match(/^(\d+)\.(\d+)\.(\d+)\.(\d+)$/);
  if (v4) {
    const [x, y] = [Number(v4[1]), Number(v4[2])];
    return x === 10 || x === 127 || x === 0 || (x === 172 && y >= 16 && y <= 31) || (x === 192 && y === 168) || (x === 169 && y === 254) || (x === 100 && y >= 64 && y <= 127);
  }
  return a === '::1' || a.startsWith('fe80:') || a.startsWith('fc') || a.startsWith('fd');
}
