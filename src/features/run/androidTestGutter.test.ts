import { describe, expect, it } from "vitest";
import type { RunConfig } from "@/platform/ipc";
import { detectRunTargets, targetConfig } from "./targets";

function gradleConfig(id: string, task: string): RunConfig {
  return {
    id,
    name: id,
    kind: "gradle",
    command: "./gradlew",
    args: [task],
    cwd: null,
    module: "app",
    env: {},
    detected: true,
    isTest: true,
    debugAdapter: null,
  };
}

describe("Android unit and instrumented test gutter targets", () => {
  const configs = [
    gradleConfig("android-unit-test:app", ":app:testDebugUnitTest"),
    gradleConfig("android-instrumented-test:app", ":app:connectedDebugAndroidTest"),
  ];

  it("routes src/test gutter runs to testDebugUnitTest with --tests", () => {
    const code = `package com.example.demo
import org.junit.Test
class MathTest {
  @Test fun adds() {}
}`;
    const rel = "app/src/test/java/com/example/demo/MathTest.kt";
    const targets = detectRunTargets(code, rel);
    const methodTarget = targets.find((t) => t.kind === "test")!;
    const cfg = targetConfig(methodTarget, rel, configs, code);
    expect(cfg?.args).toEqual([":app:testDebugUnitTest", "--tests", "com.example.demo.MathTest.adds"]);
  });

  it("routes src/androidTest gutter runs to connectedDebugAndroidTest with instrumentation class arg", () => {
    const code = `package com.example.demo
import org.junit.Test
class MainActivityTest {
  @Test fun opensHome() {}
}`;
    const rel = "app/src/androidTest/java/com/example/demo/MainActivityTest.kt";
    const targets = detectRunTargets(code, rel);
    const suiteTarget = targets.find((t) => t.kind === "suite")!;
    const methodTarget = targets.find((t) => t.kind === "test")!;

    const suiteCfg = targetConfig(suiteTarget, rel, configs, code);
    expect(suiteCfg?.args).toEqual([
      ":app:connectedDebugAndroidTest",
      "-Pandroid.testInstrumentationRunnerArguments.class=com.example.demo.MainActivityTest",
    ]);

    const methodCfg = targetConfig(methodTarget, rel, configs, code);
    expect(methodCfg?.args).toEqual([
      ":app:connectedDebugAndroidTest",
      "-Pandroid.testInstrumentationRunnerArguments.class=com.example.demo.MainActivityTest#opensHome",
    ]);
  });
});
