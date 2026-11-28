// Helpers for the EPG page and the now/next block of the stream page.

import type { EpgBrief, EpgText } from './api-types';
import { clockShort, duration } from './format';

/** "12 s ago", "4 min ago" for an RFC 3339 time; "never" when there is none. */
export function ago(time: string | null | undefined, now = Date.now()): string {
  if (!time) return 'never';
  const at = Date.parse(time);
  if (Number.isNaN(at)) return 'never';
  const seconds = (now - at) / 1000;
  return seconds < 2 ? 'just now' : `${duration(seconds)} ago`;
}

/** "20:00 to 21:30" in the browser's time zone. */
export function span(p: Pick<EpgBrief, 'start' | 'stop'>): string {
  return `${clockShort(Date.parse(p.start))} to ${clockShort(Date.parse(p.stop))}`;
}

/** The first text, which is what a person should see. */
export function firstText(texts: EpgText[] | undefined): string {
  return texts?.[0]?.text ?? '';
}

/** Absolute URL of a path on the server the dashboard is served from. */
export function absoluteUrl(path: string): string {
  return new URL(path, window.location.origin).toString();
}

/** Copies `text` to the clipboard; false when the browser refuses. */
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // Not a secure context, or no permission: fall back to a hidden field.
  }
  try {
    const field = document.createElement('textarea');
    field.value = text;
    field.setAttribute('readonly', '');
    field.style.position = 'fixed';
    field.style.opacity = '0';
    document.body.appendChild(field);
    field.select();
    const done = document.execCommand('copy');
    field.remove();
    return done;
  } catch {
    return false;
  }
}
