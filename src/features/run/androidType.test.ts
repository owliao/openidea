import { afterEach, describe, expect, it } from "vitest";
import { useBuildModel } from "@/platform/buildModel";
import type { BuildModel, RunConfig } from "@/platform/ipc";
import { useAndroidDevices } from "@/workbench/androidDevices";
import { selectAndroidVariant, syncAndroidVariantsProject, useAndroidVariants } from "@/workbench/androidVariants";
import { androidType } from "./androidType";

const MODEL: BuildModel = {
  maven: null,
  sbt: [],
  gradle: [
    {
      dir: "",
      javaVersion: 21,
      command: "./gradlew",
      env: {},
      syncedAt: null,
      stale: false,
      syncError: null,
      projects: [
        {
          path: ":app",
          name: "app",
          dir: "app",
          buildFile: "app/build.gradle.kts",
          tasks: [],
          build: null,
          android: {
            kind: "application",
            defaultVariant: "debug",
            variants: [
              { name: "debug", buildType: "debug", flavors: [], assembleTask: "assembleDebug", debuggable: true },
              {
                name: "freeRelease",
                buildType: "release",
                flavors: ["free"],
                assembleTask: "assembleFreeRelease",
                debuggable: false,
              },
            ],
          },
        },
      ],
    },
  ],
};

function makeConfig(params?: Record<string, string>): RunConfig {
  return {
    id: "android::app",
    name: "app",
    kind: "android",
    command: "./gradlew",
    args: [":app:assembleDebug"],
    cwd: null,
    env: {},
    detected: true,
    isTest: false,
    debugAdapter: "java",
    params,
  };
}

afterEach(() => {
  localStorage.clear();
  useBuildModel.setState({ root: null, model: null, gradleOffline: false });
  useAndroidVariants.setState({ root: null, selected: {} });
  useAndroidDevices.setState({
    devices: [],
    avds: [],
    preferred: null,
    root: null,
    loaded: false,
    error: null,
    busy: null,
  });
});

describe("androidType", () => {
  it("computes the Gradle assemble command line from module and variant", () => {
    expect(androidType.commandLine({ module: ":app", variant: "freeRelease" })).toEqual({
      command: "./gradlew",
      args: [":app:assembleFreeRelease"],
    });
    expect(androidType.commandLine({ module: "app" })).toEqual({
      command: "./gradlew",
      args: [":app:assembleDebug"],
    });
    expect(androidType.commandLine({})).toBeNull();
  });

  it("fills device from toolbar chooser and variant from Build Variants at launch", async () => {
    syncAndroidVariantsProject("/p");
    useBuildModel.setState({ root: "/p", model: MODEL, gradleOffline: false });
    selectAndroidVariant(":app", "freeRelease");
    useAndroidDevices.setState({
      root: "/p",
      loaded: true,
      devices: [
        { serial: "emulator-5554", state: "device", model: "Pixel_9", product: null, device: null, transportId: null },
      ],
      avds: [],
      preferred: "emulator-5554",
    });

    const prepared = await androidType.prepareLaunch!(makeConfig({ module: ":app", variant: "", device: "" }));
    expect(prepared.params?.device).toBe("emulator-5554");
    expect(prepared.params?.variant).toBe("freeRelease");

    const pinned = await androidType.prepareLaunch!(makeConfig({ module: ":app", variant: "debug", device: "USB1" }));
    expect(pinned.params?.device).toBe("USB1");
    expect(pinned.params?.variant).toBe("debug");
  });
});
