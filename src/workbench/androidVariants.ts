/**
 * Active Android build variant per module for the open project.
 *
 * Lives in `workbench/` so both the Build Variants tool window (`features/android`) and Android
 * run configurations (`features/run`) read and update the same selection without cross-feature
 * imports.
 */
import { create } from "zustand";
import type { AndroidModuleInfo, AndroidVariant, BuildModel } from "@/platform/ipc";

const STORAGE_PREFIX = "openidea.android.variants:";

export interface AndroidModuleEntry {
  /** Stable key combining Gradle build dir and project path, e.g. `:app` or `sub::app`. */
  key: string;
  /** Gradle build directory relative to project root (`""` for root build). */
  buildDir: string;
  /** Gradle project path (`:app`, `:libs:core`). */
  path: string;
  /** Short module name (`app`, `core`). */
  name: string;
  /** Project-relative module directory. */
  dir: string;
  info: AndroidModuleInfo;
}

interface AndroidVariantsState {
  root: string | null;
  /** Selected variant name by `AndroidModuleEntry.key`. */
  selected: Record<string, string>;
}

export const useAndroidVariants = create<AndroidVariantsState>(() => ({
  root: null,
  selected: {},
}));

export function androidModuleKey(buildDir: string, path: string): string {
  return buildDir ? `${buildDir}:${path}` : path;
}

/** Extracts all Gradle projects carrying Android AGP metadata. */
export function androidModulesOf(model: BuildModel | null): AndroidModuleEntry[] {
  if (!model?.gradle?.length) return [];
  const entries: AndroidModuleEntry[] = [];
  for (const build of model.gradle) {
    for (const project of build.projects) {
      if (!project.android) continue;
      entries.push({
        key: androidModuleKey(build.dir, project.path),
        buildDir: build.dir,
        path: project.path,
        name: project.name || project.path,
        dir: project.dir,
        info: project.android,
      });
    }
  }
  return entries;
}

/** Active variant for `entry`: the user's choice while it still exists, else the module default. */
export function activeAndroidVariant(
  entry: AndroidModuleEntry,
  selected: Record<string, string> = useAndroidVariants.getState().selected,
): AndroidVariant | null {
  const variants = entry.info.variants ?? [];
  if (!variants.length) return null;
  const chosen = selected[entry.key];
  if (chosen) {
    const found = variants.find((v) => v.name === chosen);
    if (found) return found;
  }
  return variants.find((v) => v.name === entry.info.defaultVariant) ?? variants[0] ?? null;
}

function readStored(root: string): Record<string, string> {
  try {
    const raw = localStorage.getItem(STORAGE_PREFIX + root);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(parsed)) {
      if (typeof v === "string" && v) out[k] = v;
    }
    return out;
  } catch {
    return {};
  }
}

function writeStored(root: string | null, selected: Record<string, string>) {
  if (!root) return;
  try {
    if (Object.keys(selected).length === 0) localStorage.removeItem(STORAGE_PREFIX + root);
    else localStorage.setItem(STORAGE_PREFIX + root, JSON.stringify(selected));
  } catch {
    // Ignore storage errors (private mode / quota).
  }
}

/** Loads persisted variant selections when switching projects. */
export function syncAndroidVariantsProject(root: string | null) {
  if (useAndroidVariants.getState().root === root) return;
  useAndroidVariants.setState({ root, selected: root ? readStored(root) : {} });
}

export function selectAndroidVariant(key: string, variantName: string) {
  const { root, selected } = useAndroidVariants.getState();
  const next = { ...selected, [key]: variantName };
  useAndroidVariants.setState({ selected: next });
  writeStored(root, next);
}

export function resetAndroidVariants() {
  const { root } = useAndroidVariants.getState();
  useAndroidVariants.setState({ selected: {} });
  writeStored(root, {});
}
