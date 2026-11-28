// Settings of the mosaic (multiviewer wall), kept per viewer in localStorage, and its kiosk mode
// (no top bar, no ribbon, the wall fills the screen). `#/mosaic?kiosk=1` opens the wall in kiosk
// mode, for a screen that shows it all day.

function read(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

function write(key: string, value: string) {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // The setting then lasts for this page view only.
  }
}

/** Columns of the wall; 0 = as many as fit. */
export const COLUMN_CHOICES = [0, 2, 3, 4, 5, 6, 8, 10, 12] as const;

function kioskInUrl(): boolean {
  const query = window.location.hash.split('?')[1] ?? '';
  return new URLSearchParams(query).get('kiosk') === '1';
}

class Mosaic {
  /** `all`, `tag:<tag>` or `category:<category>`. */
  filter = $state(read('gammity-mosaic-filter') ?? 'all');
  columns = $state(Number(read('gammity-mosaic-columns') ?? '0') || 0);
  problemsFirst = $state(read('gammity-mosaic-problems') === '1');
  names = $state(read('gammity-mosaic-names') !== '0');
  kiosk = $state(kioskInUrl());

  constructor() {
    window.addEventListener('hashchange', () => {
      if (kioskInUrl()) this.kiosk = true;
      else if (!window.location.hash.startsWith('#/mosaic')) this.kiosk = false;
    });
    document.addEventListener('fullscreenchange', () => {
      // Leaving full screen (Escape) also leaves kiosk mode, unless the URL asks for it.
      if (!document.fullscreenElement && !kioskInUrl()) this.kiosk = false;
    });
  }

  setFilter(value: string) {
    this.filter = value;
    write('gammity-mosaic-filter', value);
  }

  setColumns(value: number) {
    this.columns = value;
    write('gammity-mosaic-columns', String(value));
  }

  setProblemsFirst(value: boolean) {
    this.problemsFirst = value;
    write('gammity-mosaic-problems', value ? '1' : '0');
  }

  setNames(value: boolean) {
    this.names = value;
    write('gammity-mosaic-names', value ? '1' : '0');
  }

  /** Full screen with nothing but the wall. */
  async enterKiosk() {
    this.kiosk = true;
    try {
      await document.documentElement.requestFullscreen?.();
    } catch {
      // Not allowed (an iframe, an old browser): kiosk mode still hides the chrome.
    }
  }

  async leaveKiosk() {
    this.kiosk = false;
    if (kioskInUrl()) window.location.hash = '#/mosaic';
    if (document.fullscreenElement) {
      try {
        await document.exitFullscreen();
      } catch {
        // Already left.
      }
    }
  }
}

export const mosaic = new Mosaic();
