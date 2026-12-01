/**
 * Saved Logcat filter presets kept in `localStorage` so developers can quickly switch between
 * named query + level views (in addition to recent filter history).
 */
import type { LogcatLevel } from "@/platform/ipc";

export interface FilterPreset {
  name: string;
  query: string;
  level: LogcatLevel;
}

const KEY = "openidea.logcat.presets";
const MAX = 30;
const VALID_LEVELS = new Set<string>(["verbose", "debug", "info", "warn", "error", "fatal"]);

function store(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

function persist(list: FilterPreset[]) {
  try {
    store()?.setItem(KEY, JSON.stringify(list));
  } catch {
    // Storage unavailable or full; presets are best-effort convenience state.
  }
}

export function loadPresets(): FilterPreset[] {
  try {
    const raw = store()?.getItem(KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(parsed)) return [];
    const out: FilterPreset[] = [];
    for (const item of parsed) {
      if (!item || typeof item !== "object") continue;
      const obj = item as Partial<FilterPreset>;
      const name = typeof obj.name === "string" ? obj.name.trim() : "";
      const query = typeof obj.query === "string" ? obj.query.trim() : "";
      const level =
        typeof obj.level === "string" && VALID_LEVELS.has(obj.level) ? (obj.level as LogcatLevel) : "verbose";
      if (!name) continue;
      out.push({ name, query, level });
      if (out.length >= MAX) break;
    }
    return out;
  } catch {
    return [];
  }
}

/** Saves (or updates by case-insensitive name) a preset and returns the updated list. */
export function savePreset(preset: FilterPreset): FilterPreset[] {
  const name = preset.name.trim();
  if (!name) return loadPresets();
  const next: FilterPreset = {
    name,
    query: preset.query.trim(),
    level: VALID_LEVELS.has(preset.level) ? preset.level : "verbose",
  };
  const rest = loadPresets().filter((p) => p.name.toLowerCase() !== name.toLowerCase());
  const list = [next, ...rest].slice(0, MAX);
  persist(list);
  return list;
}

export function removePreset(name: string): FilterPreset[] {
  const target = name.trim().toLowerCase();
  const list = loadPresets().filter((p) => p.name.toLowerCase() !== target);
  persist(list);
  return list;
}
