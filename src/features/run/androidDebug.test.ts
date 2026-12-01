import { describe, expect, it } from "vitest";
import { parseJdwpReady } from "./androidDebug";

describe("parseJdwpReady", () => {
  it("parses the JDWP ready marker emitted by ide-run", () => {
    expect(parseJdwpReady("OPENIDEA_ANDROID_JDWP=emulator-5554|51234|4242|com.example.demo\n")).toEqual({
      serial: "emulator-5554",
      port: 51234,
      pid: 4242,
      pkg: "com.example.demo",
    });
  });

  it("ignores unrelated lines and malformed markers", () => {
    expect(parseJdwpReady("BUILD SUCCESSFUL in 2s")).toBeNull();
    expect(parseJdwpReady("OPENIDEA_ANDROID_JDWP=emulator-5554|bad|4242|com.example")).toBeNull();
    expect(parseJdwpReady("OPENIDEA_ANDROID_JDWP=emulator-5554|51234")).toBeNull();
  });
});
