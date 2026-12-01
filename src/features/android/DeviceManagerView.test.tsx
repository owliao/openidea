import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { useAndroidDevices } from "@/workbench/androidDevices";
import { DeviceManagerView } from "./DeviceManagerView";

describe("DeviceManagerView", () => {
  let quickControls: Array<{ serial: string; control: unknown }> = [];

  beforeEach(() => {
    quickControls = [];
    useAndroidDevices.setState({ devices: [], avds: [], preferred: null, loaded: false, error: null });
    mockIPC((cmd, args) => {
      if (cmd === "android_devices") {
        return [
          {
            serial: "emulator-5554",
            state: "device",
            model: "Pixel_9",
            product: null,
            device: null,
            transportId: "1",
          },
        ];
      }
      if (cmd === "android_avds") {
        return [
          {
            name: "Pixel_9_API_36",
            displayName: "Pixel 9 API 36",
            apiLevel: "android-36",
            abi: "arm64-v8a",
            deviceName: "pixel_9",
          },
        ];
      }
      if (cmd === "android_device_props") {
        return { release: "16", sdkInt: 36, abi: "arm64-v8a", avdName: "Pixel_9_API_36" };
      }
      if (cmd === "android_device_quick_control") {
        quickControls.push(args as { serial: string; control: unknown });
        return null;
      }
      return null;
    });
  });

  afterEach(() => {
    cleanup();
    clearMocks();
  });

  it("renders running devices with quick controls and virtual AVD tab", async () => {
    await act(async () => void render(<DeviceManagerView />));
    expect(screen.getByText("Pixel 9")).toBeVisible();
    expect(screen.getByText(/API 36/)).toBeVisible();

    await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Home" })));
    expect(quickControls).toEqual([{ serial: "emulator-5554", control: { kind: "keyEvent", keycode: 3 } }]);

    fireEvent.click(screen.getByRole("tab", { name: /Virtual/ }));
    expect(screen.getByText("Pixel 9 API 36")).toBeVisible();
  });
});
