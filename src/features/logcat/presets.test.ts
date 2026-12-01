import { beforeEach, describe, expect, it } from "vitest";
import { loadPresets, removePreset, savePreset } from "./presets";

describe("logcat filter presets", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("saves, updates case-insensitively, and removes presets", () => {
    expect(loadPresets()).toEqual([]);

    savePreset({ name: "My App", query: "package:mine", level: "debug" });
    savePreset({ name: "Errors", query: "", level: "error" });
    expect(loadPresets()).toEqual([
      { name: "Errors", query: "", level: "error" },
      { name: "My App", query: "package:mine", level: "debug" },
    ]);

    savePreset({ name: "my app", query: "package:mine -tag:chatty", level: "info" });
    expect(loadPresets()).toEqual([
      { name: "my app", query: "package:mine -tag:chatty", level: "info" },
      { name: "Errors", query: "", level: "error" },
    ]);

    removePreset("ERRORS");
    expect(loadPresets()).toEqual([{ name: "my app", query: "package:mine -tag:chatty", level: "info" }]);
  });
});
