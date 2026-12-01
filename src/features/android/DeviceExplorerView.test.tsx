import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useAndroidDevices } from "@/workbench/androidDevices";
import * as actions from "@/platform/actions";
import { DeviceExplorerView } from "./DeviceExplorerView";

describe("DeviceExplorerView", () => {
  beforeEach(() => {
    useAndroidDevices.setState({
      devices: [
        {
          serial: "emulator-5554",
          state: "device",
          model: "Pixel_9",
          product: null,
          device: null,
          transportId: "1",
        },
      ],
      avds: [],
      preferred: "emulator-5554",
      loaded: true,
      error: null,
      root: null,
      busy: null,
    });
    mockIPC((cmd, args) => {
      if (cmd === "android_devices") return useAndroidDevices.getState().devices;
      if (cmd === "android_avds") return [];
      if (cmd === "android_debuggable_processes") return [{ pid: 1001, name: "com.example.app" }];
      if (cmd === "android_device_fs_list") {
        const { remotePath } = args as { remotePath: string };
        if (remotePath === "/sdcard") {
          return [
            {
              name: "databases",
              path: "/sdcard/databases",
              isDir: true,
              isSymlink: false,
              size: 4096,
              modified: "2026-12-01 12:00",
              permissions: "drwxrwx--x",
            },
            {
              name: "app.db",
              path: "/sdcard/app.db",
              isDir: false,
              isSymlink: false,
              size: 8192,
              modified: "2026-12-01 12:05",
              permissions: "-rw-------",
            },
          ];
        }
        return [];
      }
      if (cmd === "android_device_fs_pull") return "/tmp/openidea-android-fs/emulator-5554/app.db";
      return null;
    });
  });

  afterEach(() => {
    vi.restoreAllMocks();
    cleanup();
    clearMocks();
  });

  it("lists device entries and opens .db files via db.openSqliteFile action", async () => {
    const execSpy = vi.spyOn(actions, "executeAction").mockResolvedValue(true);
    await act(async () => void render(<DeviceExplorerView />));
    expect(screen.getByRole("cell", { name: "databases" })).toBeVisible();
    expect(screen.getByRole("cell", { name: "app.db" })).toBeVisible();

    await act(async () => void fireEvent.doubleClick(screen.getByText("app.db")));
    expect(execSpy).toHaveBeenCalledWith("db.openSqliteFile", {
      path: "/tmp/openidea-android-fs/emulator-5554/app.db",
      name: "app.db (emulator-5554)",
    });
  });
});
