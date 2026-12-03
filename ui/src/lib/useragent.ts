// A short, readable player name from a raw User-Agent header ("Chrome on macOS", "VLC 3.0",
// "ffmpeg"). Pure and heuristic: only used when no known player or explicit player name matches.

function os(ua: string): string {
  if (/iPhone|iPad|iPod/.test(ua)) return 'iOS';
  if (/Android/.test(ua)) return 'Android';
  if (/CrOS/.test(ua)) return 'ChromeOS';
  if (/Windows/.test(ua)) return 'Windows';
  if (/Mac OS X|Macintosh/.test(ua)) return 'macOS';
  if (/Linux|X11/.test(ua)) return 'Linux';
  return '';
}

function browser(ua: string): string {
  if (/Edg(e|A|iOS)?\//.test(ua)) return 'Edge';
  if (/OPR\/|Opera/.test(ua)) return 'Opera';
  if (/SamsungBrowser/.test(ua)) return 'Samsung Internet';
  if (/Firefox\/|FxiOS/.test(ua)) return 'Firefox';
  if (/Chrome\/|CriOS/.test(ua)) return 'Chrome';
  if (/Safari\//.test(ua) && /Version\//.test(ua)) return 'Safari';
  return '';
}

const major2 = (v: string | undefined) => (v ? v.split('.').slice(0, 2).join('.') : '');

/** A short name for a user agent, or '' when it is empty. Unknown agents give their first product token. */
export function parseUserAgent(raw: string | null | undefined): string {
  const ua = (raw ?? '').trim();
  if (!ua) return '';
  let m: RegExpMatchArray | null;

  if ((m = ua.match(/VLC\/([\d.]+)/i)) || /LibVLC/i.test(ua)) return `VLC ${major2(m?.[1])}`.trim();
  if (/Kodi/i.test(ua)) return `Kodi${(m = ua.match(/Kodi\/([\d.]+)/i)) ? ' ' + major2(m[1]) : ''}`;
  if (/ExoPlayer|stagefright|androidx\.media3/i.test(ua)) return 'ExoPlayer';
  if (/Lavf|ffmpeg|ffprobe/i.test(ua)) return /ffprobe/i.test(ua) ? 'ffprobe' : 'ffmpeg';
  if (/GStreamer|gst-launch|souphttpsrc/i.test(ua)) return 'GStreamer';
  if (/^curl\//i.test(ua)) return 'curl';
  if (/^Wget/i.test(ua)) return 'Wget';
  if (/Flussonic/i.test(ua)) return 'Flussonic';
  if (/Astra/i.test(ua)) return 'Astra';
  if (/AppleCoreMedia/i.test(ua)) return `Apple player${os(ua) ? ' on ' + os(ua) : ''}`.replace('Apple player on ', 'Apple player on ');
  if (/MAG\d*|Infomir|STB|SmartTV|SMART-TV|HbbTV|Tizen|Web0S|webOS|NetCast|Roku|AFT[A-Z]|BRAVIA|Android TV|Enigma2|Dreambox/i.test(ua) && !/Macintosh|Windows NT/.test(ua)) {
    const tv = ua.match(/\b(Tizen|Web0S|webOS|Roku|Enigma2|Dreambox|Infomir|MAG\d+|BRAVIA|HbbTV)\b/i);
    return tv ? `Set-top box (${tv[1]})` : 'Set-top box';
  }
  if (/hls\.js/i.test(ua)) return `hls.js${browser(ua) ? ' in ' + browser(ua) : ''}`;

  const b = browser(ua);
  if (b) {
    const o = os(ua);
    return o ? `${b} on ${o}` : b;
  }
  const first = ua.match(/^([A-Za-z][\w.\- ]*?)(?:\/([\d.]+))?(?:[\s(;]|$)/);
  if (first) return `${first[1]}${first[2] ? ' ' + major2(first[2]) : ''}`.slice(0, 32);
  return ua.slice(0, 32);
}
