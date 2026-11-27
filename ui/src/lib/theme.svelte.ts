// Light/dark theme: follows prefers-color-scheme until the user picks one; the choice is stored in localStorage.

export type Theme = 'light' | 'dark';

const KEY = 'gammity-theme';

function stored(): Theme | null {
  try {
    const value = window.localStorage.getItem(KEY);
    return value === 'light' || value === 'dark' ? value : null;
  } catch {
    return null;
  }
}

function system(): Theme {
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
}

class ThemeState {
  current = $state<Theme>('light');
  explicit = false;

  apply(theme: Theme, persist: boolean) {
    this.current = theme;
    if (persist) {
      this.explicit = true;
      document.documentElement.dataset.theme = theme;
      try {
        window.localStorage.setItem(KEY, theme);
      } catch {
        // Storage can be unavailable (private mode); the theme then lasts for this page view only.
      }
    }
  }

  toggle() {
    this.apply(this.current === 'dark' ? 'light' : 'dark', true);
  }
}

export const theme = new ThemeState();

export function initTheme() {
  const saved = stored();
  if (saved) {
    theme.apply(saved, true);
  } else {
    theme.apply(system(), false);
  }
  window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
    if (!theme.explicit) theme.apply(system(), false);
  });
}
