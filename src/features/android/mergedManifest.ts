/**
 * Actions for inspecting AGP's merged AndroidManifest.xml (and optional merger blame report)
 * and triggering Gradle Android source generation (`compile<Variant>Sources`).
 */
import { useBuildModel } from "@/platform/buildModel";
import { tx } from "@/platform/i18n";
import { call, commands } from "@/platform/ipc";
import { activeAndroidVariant, androidModulesOf } from "@/workbench/androidVariants";
import { editorService, notifications } from "@/workbench/contributions";

function primaryAndroidTarget(): { module: string; variant: string } | null {
  const mods = androidModulesOf(useBuildModel.getState().model);
  if (!mods.length) return null;
  const target = mods.find((m) => m.info.kind === "application") ?? mods[0]!;
  const variant = activeAndroidVariant(target)?.name ?? target.info.defaultVariant ?? "debug";
  return { module: target.path, variant };
}

/** Opens the AGP-generated merged `AndroidManifest.xml` (and merger report when requested). */
export async function openMergedAndroidManifest(openBlameReport = false): Promise<void> {
  const target = primaryAndroidTarget();
  if (!target) {
    notifications().notify({ group: "android", level: "warning", title: "No Android module found" });
    return;
  }
  try {
    const merged = await call(commands.androidMergedManifest(target.module, target.variant));
    if (!merged) {
      notifications().notify({
        group: "android",
        level: "warning",
        title: "Merged AndroidManifest.xml not found",
        body: tx`Build or run Generate Android Sources for ${target.module} (${target.variant}) first.`,
      });
      return;
    }
    const pathToOpen = openBlameReport && merged.blamePath ? merged.blamePath : merged.manifestPath;
    await editorService().openFile(pathToOpen, { focus: true });
    if (!openBlameReport && merged.blamePath) {
      notifications().notify({
        group: "android",
        level: "info",
        title: "Opened merged AndroidManifest.xml",
        body: merged.blamePath,
      });
    }
  } catch (e) {
    notifications().notify({
      group: "android",
      level: "error",
      title: "Could not open merged AndroidManifest.xml",
      body: e instanceof Error ? e.message : String(e),
    });
  }
}

/** Runs `:<module>:compile<Variant>Sources` to populate `R`, BuildConfig and ViewBinding sources. */
export async function generateAndroidSources(): Promise<boolean> {
  const target = primaryAndroidTarget();
  if (!target) {
    notifications().notify({ group: "android", level: "warning", title: "No Android module found" });
    return false;
  }
  const { module: mod, variant } = target;
  notifications().notify({
    group: "android",
    level: "info",
    title: "Generating Android sources…",
    body: `${mod} (${variant})`,
  });
  try {
    const task = await call(commands.androidGenerateSources(mod, variant));
    notifications().notify({
      group: "android",
      level: "info",
      title: "Android sources generated",
      body: task,
    });
    return true;
  } catch (e) {
    notifications().notify({
      group: "android",
      level: "error",
      title: "Android source generation failed",
      body: e instanceof Error ? e.message : String(e),
    });
    return false;
  }
}
