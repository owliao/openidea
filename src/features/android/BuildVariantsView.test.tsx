import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { useBuildModel } from "@/platform/buildModel";
import type { BuildModel } from "@/platform/ipc";
import {
  activeAndroidVariant,
  androidModulesOf,
  resetAndroidVariants,
  selectAndroidVariant,
  syncAndroidVariantsProject,
  useAndroidVariants,
} from "@/workbench/androidVariants";
import { BuildVariantsView } from "./BuildVariantsView";

const SAMPLE_MODEL: BuildModel = {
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
          path: ":",
          name: "demo",
          dir: "",
          buildFile: "build.gradle.kts",
          tasks: [],
          build: null,
        },
        {
          path: ":app",
          name: "app",
          dir: "app",
          buildFile: "app/build.gradle.kts",
          tasks: [],
          build: null,
          android: {
            kind: "application",
            namespace: "com.example.demo",
            applicationId: "com.example.demo.app",
            compileSdk: "android-36",
            minSdk: 24,
            targetSdk: 36,
            defaultVariant: "debug",
            variants: [
              {
                name: "debug",
                buildType: "debug",
                flavors: [],
                applicationId: "com.example.demo.app",
                assembleTask: "assembleDebug",
                debuggable: true,
              },
              {
                name: "release",
                buildType: "release",
                flavors: [],
                applicationId: "com.example.demo.app",
                assembleTask: "assembleRelease",
                debuggable: false,
              },
            ],
          },
        },
      ],
    },
  ],
};

beforeEach(() => {
  localStorage.clear();
  syncAndroidVariantsProject("/project/demo");
  useBuildModel.setState({ root: "/project/demo", model: SAMPLE_MODEL, gradleOffline: false });
});

afterEach(() => {
  useBuildModel.setState({ root: null, model: null, gradleOffline: false });
  useAndroidVariants.setState({ root: null, selected: {} });
  localStorage.clear();
});

describe("BuildVariantsView", () => {
  it("lists Android modules and switches active build variants", () => {
    render(<BuildVariantsView />);
    expect(screen.getByText(":app")).toBeInTheDocument();
    expect(screen.getByText("Application")).toBeInTheDocument();
    expect(screen.getByText("com.example.demo.app · android-36 · min 24")).toBeInTheDocument();

    const entries = androidModulesOf(SAMPLE_MODEL);
    expect(activeAndroidVariant(entries[0]!)?.name).toBe("debug");

    act(() => selectAndroidVariant(":app", "release"));
    expect(activeAndroidVariant(entries[0]!)?.name).toBe("release");
    expect(activeAndroidVariant(entries[0]!)?.assembleTask).toBe("assembleRelease");

    fireEvent.click(screen.getByRole("button", { name: "Reset Build Variants to Default" }));
    expect(activeAndroidVariant(entries[0]!)?.name).toBe("debug");
  });

  it("shows empty state when no Android modules exist", () => {
    useBuildModel.setState({
      root: "/project/plain",
      model: { maven: null, gradle: [], sbt: [] },
      gradleOffline: false,
    });
    resetAndroidVariants();
    render(<BuildVariantsView />);
    expect(screen.getByText("No Android modules found")).toBeInTheDocument();
  });
});
