// Copy to the clipboard with a message. `navigator.clipboard` only exists in a secure context
// (https or localhost); on plain http the old selection trick still works.

import { toasts } from './toast.svelte';

export async function copyText(text: string, what = 'Copied.'): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    let ok = false;
    try {
      ok = document.execCommand('copy');
    } catch {
      ok = false;
    }
    area.remove();
    if (!ok) {
      toasts.show('warn', 'The browser did not allow copying. Select the text and copy it by hand.');
      return false;
    }
  }
  toasts.show('ok', what, 2500);
  return true;
}
