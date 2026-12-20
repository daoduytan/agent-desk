export type ThemePreference = "system" | "dark" | "light";
export type EffectiveTheme = "dark" | "light";

export const THEME_STORAGE_KEY = "agent_desk_theme_preference_v1";

interface MinimalStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export function normalizeThemePreference(raw: unknown): ThemePreference {
  if (raw === "light" || raw === "dark" || raw === "system") {
    return raw;
  }
  return "system";
}

export function resolveEffectiveTheme(
  pref: ThemePreference,
  prefersDark: boolean
): EffectiveTheme {
  if (pref === "light") return "light";
  if (pref === "dark") return "dark";
  return prefersDark ? "dark" : "light";
}

function defaultStorage(): MinimalStorage | null {
  try {
    return typeof localStorage !== "undefined" ? localStorage : null;
  } catch {
    return null;
  }
}

export function loadThemePreference(storage: MinimalStorage | null = defaultStorage()): ThemePreference {
  if (!storage) return "system";
  try {
    return normalizeThemePreference(storage.getItem(THEME_STORAGE_KEY));
  } catch {
    return "system";
  }
}

export function saveThemePreference(
  pref: ThemePreference,
  storage: MinimalStorage | null = defaultStorage()
): void {
  if (!storage) return;
  try {
    storage.setItem(THEME_STORAGE_KEY, pref);
  } catch {
    // ignore storage quota errors
  }
}

export function applyThemePreference(pref: ThemePreference): EffectiveTheme {
  const prefersDark =
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-color-scheme: dark)").matches
      : true;
  const effective = resolveEffectiveTheme(pref, prefersDark);
  if (typeof document !== "undefined") {
    document.documentElement.dataset.theme = effective;
  }
  return effective;
}
