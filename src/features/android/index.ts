/**
 * Android development feature: Build Variants tool window (registered only while the open project
 * has Android Gradle modules) and Android workbench actions.
 */
import { executeAction, registerActions } from "@/platform/actions";
import { useBuildModel } from "@/platform/buildModel";
import { setContext } from "@/platform/context";
import { useProject } from "@/platform/project";
import { lazyComponent } from "@/ui";
import { registerToolWindow } from "@/workbench/contributions";
import { androidModulesOf, resetAndroidVariants, syncAndroidVariantsProject } from "@/workbench/androidVariants";
import { attachDebuggerToAndroidProcess } from "./attachDebugger";

const ANDROID_WHEN = "projectOpen && android.project";

export function activate(): () => void {
  let disposeToolWindow: (() => void) | null = null;

  const sync = () => {
    const root = useProject.getState().project?.root ?? null;
    syncAndroidVariantsProject(root);
    const hasAndroid = !!root && androidModulesOf(useBuildModel.getState().model).length > 0;
    setContext("android.project", hasAndroid);
    if (hasAndroid && !disposeToolWindow) {
      disposeToolWindow = registerToolWindow({
        id: "android-build-variants",
        title: "Build Variants",
        icon: "toolwindow-build-variants",
        anchor: "left",
        order: 28,
        component: lazyComponent(() => import("./BuildVariantsView").then((m) => m.BuildVariantsView)),
      });
    } else if (!hasAndroid && disposeToolWindow) {
      disposeToolWindow();
      disposeToolWindow = null;
    }
  };

  const unsubBuild = useBuildModel.subscribe(sync);
  const unsubProject = useProject.subscribe(sync);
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
  ]);

  sync();

  return () => {
    unsubBuild();
    unsubProject();
    disposeActions();
    disposeToolWindow?.();
    setContext("android.project", false);
    syncAndroidVariantsProject(null);
  };
}
