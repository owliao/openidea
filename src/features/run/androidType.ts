/**
 * Android App run configuration type: builds a Gradle Android application module, installs its APK
 * and launches its Activity or deep link on the chosen device or AVD (`ide_run::android`).
 */
import { useBuildModel } from "@/platform/buildModel";
import type { RunConfigTypeContribution } from "@/workbench/contributions";
import { androidDeviceFor } from "@/workbench/androidDevices";
import { activeAndroidVariant, androidModulesOf } from "@/workbench/androidVariants";

function capitalize(s: string): string {
  return s ? s[0]!.toUpperCase() + s.slice(1) : "";
}

function resolveActiveVariant(modulePath: string): string {
  const modules = androidModulesOf(useBuildModel.getState().model);
  const norm = modulePath.trim().startsWith(":") ? modulePath.trim() : `:${modulePath.trim()}`;
  const entry = modules.find((m) => m.path === norm || m.path === modulePath.trim());
  if (!entry) return "debug";
  return activeAndroidVariant(entry)?.name ?? entry.info.defaultVariant ?? "debug";
}

export const androidType: RunConfigTypeContribution = {
  id: "android",
  label: "Android App",
  icon: "android-device",
  description: "Build an Android Gradle module, install its APK and launch it on a connected device or AVD",
  debugAdapter: "java",
  fields: [
    { key: "module", label: "Gradle module", mono: true, required: true, placeholder: ":app" },
    {
      key: "variant",
      label: "Build variant",
      mono: true,
      placeholder: "Follows Build Variants tool window",
    },
    {
      key: "device",
      label: "Target device",
      mono: true,
      placeholder: "Follows toolbar device chooser",
      hint: "A device serial or avd:<name> pins this configuration to it",
    },
    {
      key: "launch",
      label: "Launch",
      control: "select",
      options: [
        { value: "default", label: "Default Activity" },
        { value: "activity", label: "Specified Activity" },
        { value: "url", label: "URL (Deep Link)" },
        { value: "nothing", label: "Nothing" },
      ],
    },
    { key: "activity", label: "Activity", mono: true, placeholder: ".MainActivity" },
    { key: "deepLink", label: "Deep link URL", mono: true, placeholder: "https://example.com/open" },
    { key: "installFlags", label: "Install flags", mono: true, placeholder: "-r -t" },
    { key: "clearData", label: "Clear app data before launch", control: "checkbox" },
  ],
  prepareLaunch: async (config) => {
    const params: Record<string, string> = { ...config.params };
    if (!params.device?.trim()) params.device = androidDeviceFor(config) ?? "";
    if (!params.variant?.trim()) params.variant = resolveActiveVariant(params.module ?? ":app");
    return { ...config, params };
  },
  commandLine: (p) => {
    const module = p.module?.trim();
    if (!module) return null;
    const variant = p.variant?.trim() || "debug";
    const task = `assemble${capitalize(variant)}`;
    const target = module === ":" ? task : `${module.startsWith(":") ? module : `:${module}`}:${task}`;
    return { command: "./gradlew", args: [target] };
  },
};
