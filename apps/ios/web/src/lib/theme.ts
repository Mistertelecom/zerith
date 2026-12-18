export type ThemePref = 'dark' | 'light' | 'auto';
export type EffectiveTheme = 'dark' | 'light';

export const THEME_STORAGE_KEY = 'zerith.theme';

export function parseThemePref(raw: string | null | undefined): ThemePref {
  if (raw === 'light' || raw === 'auto' || raw === 'dark') return raw;
  return 'dark';
}

export function systemPrefersLight(): boolean {
  try {
    return window.matchMedia('(prefers-color-scheme: light)').matches;
  } catch {
    return false;
  }
}

export function resolveTheme(pref: ThemePref): EffectiveTheme {
  if (pref === 'auto') return systemPrefersLight() ? 'light' : 'dark';
  return pref;
}

/** Aplica o tema no <html> e atualiza theme-color / color-scheme. */
export function applyTheme(effective: EffectiveTheme): void {
  const root = document.documentElement;
  root.dataset.theme = effective;
  root.style.colorScheme = effective;
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.setAttribute('content', effective === 'light' ? '#eef2fa' : '#05070c');
}
