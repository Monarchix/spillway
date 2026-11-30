/**
 * Appearance override.
 *
 * The palette follows Windows by default, which is the right behaviour and what
 * most people want. This exists for the case it does not cover: leaving a
 * transfer running overnight on a machine set to light.
 */
export type Theme = "system" | "light" | "dark";

const KEY = "spillway.theme";

export function storedTheme(): Theme {
  const v = localStorage.getItem(KEY);
  return v === "light" || v === "dark" ? v : "system";
}

export function applyTheme(theme: Theme): void {
  const root = document.documentElement;
  if (theme === "system") {
    // Removing the attribute hands control back to prefers-color-scheme; a
    // "system" value would need matching in every media query instead.
    root.removeAttribute("data-theme");
    localStorage.removeItem(KEY);
  } else {
    root.setAttribute("data-theme", theme);
    localStorage.setItem(KEY, theme);
  }
}

/** Run before first paint so the window never flashes the wrong palette. */
export function applyStoredTheme(): void {
  applyTheme(storedTheme());
}
