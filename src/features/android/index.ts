/**
 * Android development feature: Build Variants tool window (registered only while the open project
 * has Android Gradle modules) and Android workbench actions.
 */
import { executeAction, registerActions } from "@/platform/actions";
import { useBuildModel } from "@/platform/buildModel";
import { setContext } from "@/platform/context";
import { useProject } from "@/platform/project";
import { lazyComponent } from "@/ui";
import { registerToolWindow, registerWorkbenchBanner } from "@/workbench/contributions";
import { androidModulesOf, resetAndroidVariants, syncAndroidVariantsProject } from "@/workbench/androidVariants";
import { AndroidSourcesBanner } from "./AndroidSourcesBanner";
import { attachDebuggerToAndroidProcess } from "./attachDebugger";
import { registerDeviceEditSync } from "./deviceSync";
import { dumpAndroidHeap } from "./dumpHeap";
import { clearAndroidLintDiagnostics, runAndroidLint } from "./lint";
import { generateAndroidSources, openMergedAndroidManifest } from "./mergedManifest";
import { registerAndroidResources } from "./resources";

const ANDROID_WHEN = "projectOpen && android.project";

export function activate(): () => void {
  let disposeToolWindows: (() => void)[] = [];

  const sync = () => {
    const root = useProject.getState().project?.root ?? null;
    syncAndroidVariantsProject(root);
    const hasAndroid = !!root && androidModulesOf(useBuildModel.getState().model).length > 0;
    setContext("android.project", hasAndroid);
    if (hasAndroid && disposeToolWindows.length === 0) {
      disposeToolWindows = [
        registerToolWindow({
          id: "android-build-variants",
          title: "Build Variants",
          icon: "toolwindow-build-variants",
          anchor: "left",
          order: 28,
          component: lazyComponent(() => import("./BuildVariantsView").then((m) => m.BuildVariantsView)),
        }),
        registerToolWindow({
          id: "android-device-manager",
          title: "Device Manager",
          icon: "android-device",
          anchor: "right",
          order: 32,
          component: lazyComponent(() => import("./DeviceManagerView").then((m) => m.DeviceManagerView)),
        }),
        registerToolWindow({
          id: "android-device-explorer",
          title: "Device Explorer",
          icon: "folder",
          anchor: "right",
          order: 33,
          component: lazyComponent(() => import("./DeviceExplorerView").then((m) => m.DeviceExplorerView)),
        }),
        registerToolWindow({
          id: "android-layout-inspector",
          title: "Layout Inspector",
          icon: "layout",
          anchor: "right",
          order: 34,
          component: lazyComponent(() => import("./LayoutInspectorView").then((m) => m.LayoutInspectorView)),
        }),
      ];
    } else if (!hasAndroid && disposeToolWindows.length > 0) {
      for (const dispose of disposeToolWindows) dispose();
      disposeToolWindows = [];
    }
  };

  const unsubBuild = useBuildModel.subscribe(sync);
  const unsubProject = useProject.subscribe(sync);
  const disposeResources = registerAndroidResources();
  const disposeDeviceSync = registerDeviceEditSync();
  const disposeBanner = registerWorkbenchBanner({
    id: "android.generatedSources",
    component: AndroidSourcesBanner,
  });
  const disposeActions = registerActions([
    {
      id: "android.reloadVariants",
      title: "Reload Gradle Projects",
      category: "Android",
      icon: "refresh",
      when: ANDROID_WHEN,
      run: () => void executeAction("gradle.reload"),
    },
    {
      id: "android.resetBuildVariants",
      title: "Reset Build Variants to Default",
      category: "Android",
      icon: "revert",
      when: ANDROID_WHEN,
      run: () => resetAndroidVariants(),
    },
    {
      id: "android.attachDebugger",
      title: "Attach Debugger to Android Process",
      category: "Android",
      icon: "debug",
      when: "projectOpen",
      run: () => void attachDebuggerToAndroidProcess(),
    },
    {
      id: "android.dumpHeap",
      title: "Dump Android App Heap (HPROF)",
      category: "Android",
      icon: "heap-snapshot",
      when: "projectOpen",
      run: () => void dumpAndroidHeap(),
    },
    {
      id: "android.runLint",
      title: "Run Android Lint",
      category: "Android",
      icon: "toolwindow-problems",
      when: ANDROID_WHEN,
      run: () => void runAndroidLint(),
    },
    {
      id: "android.clearLint",
      title: "Clear Android Lint Diagnostics",
      category: "Android",
      icon: "trash",
      when: ANDROID_WHEN,
      run: () => clearAndroidLintDiagnostics(),
    },
    {
      id: "android.openMergedManifest",
      title: "Open Merged AndroidManifest.xml",
      category: "Android",
      icon: "file-xml",
      when: ANDROID_WHEN,
      run: () => void openMergedAndroidManifest(false),
    },
    {
      id: "android.openMergedManifestReport",
      title: "Open Manifest Merger Report",
      category: "Android",
      icon: "file-text",
      when: ANDROID_WHEN,
      run: () => void openMergedAndroidManifest(true),
    },
    {
      id: "android.generateSources",
      title: "Generate Android Sources",
      category: "Android",
      icon: "build-project",
      when: ANDROID_WHEN,
      run: () => void generateAndroidSources(),
    },
  ]);

  sync();

  return () => {
    unsubBuild();
    unsubProject();
    disposeResources();
    disposeDeviceSync();
    disposeBanner();
    disposeActions();
    for (const dispose of disposeToolWindows) dispose();
    disposeToolWindows = [];
    setContext("android.project", false);
    syncAndroidVariantsProject(null);
  };
}
