import test from "node:test";
import assert from "node:assert/strict";
import {
  loadThemePreference,
  normalizeThemePreference,
  resolveEffectiveTheme,
  saveThemePreference,
} from "../src/lib/theme.ts";

test("theme preference normalization and effective theme resolution", () => {
  assert.equal(normalizeThemePreference("light"), "light");
  assert.equal(normalizeThemePreference("dark"), "dark");
  assert.equal(normalizeThemePreference("system"), "system");
  assert.equal(normalizeThemePreference("unknown"), "system");

  assert.equal(resolveEffectiveTheme("system", true), "dark");
  assert.equal(resolveEffectiveTheme("system", false), "light");
  assert.equal(resolveEffectiveTheme("dark", false), "dark");
  assert.equal(resolveEffectiveTheme("light", true), "light");
});

test("loadThemePreference and saveThemePreference use storage safely", () => {
  const map = new Map<string, string>();
  const storage = {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => {
      map.set(k, v);
    },
  };
  assert.equal(loadThemePreference(storage), "system");
  saveThemePreference("light", storage);
  assert.equal(loadThemePreference(storage), "light");
  saveThemePreference("dark", storage);
  assert.equal(loadThemePreference(storage), "dark");
});
