import { describe, expect, it, vi } from "vitest";
import { _emitEditorEvent } from "@/editor/api";
import { isEditableDeviceTextFile, registerDeviceEditSync, trackDeviceEdit } from "./deviceSync";

const pushSpy = vi.fn(async () => ({ status: "ok" as const, data: null }));

vi.mock("@/platform/ipc", () => ({
  call: <T>(p: Promise<{ status: "ok"; data: T }>) => p.then((r) => r.data),
  commands: {
    androidDeviceFsPush: (...args: unknown[]) => pushSpy(...(args as [])),
  },
}));

vi.mock("@/workbench/contributions", () => ({
  notifications: () => ({ notify: vi.fn() }),
}));

describe("deviceSync", () => {
  it("detects editable device text files and pushes changes on save", async () => {
    expect(isEditableDeviceTextFile("prefs.xml")).toBe(true);
    expect(isEditableDeviceTextFile("state.json")).toBe(true);
    expect(isEditableDeviceTextFile("app.db")).toBe(false);
    expect(isEditableDeviceTextFile("photo.png")).toBe(false);

    const dispose = registerDeviceEditSync();
    trackDeviceEdit("/tmp/prefs.xml", {
      serial: "emulator-5554",
      remotePath: "/data/data/com.example/shared_prefs/prefs.xml",
      runAsPackage: "com.example",
    });

    _emitEditorEvent({ type: "docSaved", doc: 1, path: "/tmp/prefs.xml" });
    await Promise.resolve();
    expect(pushSpy).toHaveBeenCalledWith(
      "emulator-5554",
      "/tmp/prefs.xml",
      "/data/data/com.example/shared_prefs/prefs.xml",
      "com.example",
    );

    pushSpy.mockClear();
    _emitEditorEvent({ type: "docClosed", doc: 1, path: "/tmp/prefs.xml" });
    _emitEditorEvent({ type: "docSaved", doc: 1, path: "/tmp/prefs.xml" });
    await Promise.resolve();
    expect(pushSpy).not.toHaveBeenCalled();

    dispose();
  });
});
