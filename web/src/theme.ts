// Colour mode: "system" follows the operating system (default), "light"/"dark" are an explicit
// choice. The mode lives in `flown6-theme-mode`; `flown6-theme` keeps the resolved value so the
// first paint does not flash.
import { useEffect, useState } from "react";
import { saveSetting } from "./launcher/settings";

export type Theme = "light" | "dark";
export type ThemeMode = Theme | "system";
export const THEME_MODES: readonly ThemeMode[] = ["system", "light", "dark"];

const KEY = "flown6-theme";
const MODE = "flown6-theme-mode";
const listeners = new Set<() => void>();

function read(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
function write(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // without storage the mode applies to this page only
  }
}

const query = typeof window !== "undefined" && typeof window.matchMedia === "function" ? window.matchMedia("(prefers-color-scheme: dark)") : null;

export function isThemeMode(v: unknown): v is ThemeMode {
  return v === "system" || v === "light" || v === "dark";
}

/** What the operating system asks for. */
export function systemTheme(): Theme {
  return query?.matches ? "dark" : "light";
}

export function themeMode(): ThemeMode {
  const m = read(MODE);
  return m === "light" || m === "dark" ? m : "system";
}

/** The theme in effect: the explicit choice, otherwise that of the operating system. */
export function currentTheme(): Theme {
  const m = themeMode();
  return m === "system" ? systemTheme() : m;
}

function apply() {
  const theme = currentTheme();
  document.documentElement.dataset.theme = theme;
  write(KEY, theme);
  for (const f of listeners) f();
}

/** `persist: false` when the value comes from the shared settings (no write back). */
export function setThemeMode(mode: ThemeMode, persist = true) {
  write(MODE, mode);
  apply();
  if (persist) saveSetting({ theme: mode });
}

// The operating system switches while the program is open.
query?.addEventListener?.("change", () => {
  if (themeMode() === "system") apply();
});

/** Theme in effect and chosen mode; re-renders when either changes. */
export function useTheme(): { theme: Theme; mode: ThemeMode } {
  const [state, setState] = useState(() => ({ theme: currentTheme(), mode: themeMode() }));
  useEffect(() => {
    const update = () => setState({ theme: currentTheme(), mode: themeMode() });
    listeners.add(update);
    update();
    return () => {
      listeners.delete(update);
    };
  }, []);
  return state;
}
