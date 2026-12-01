import { afterEach, describe, expect, it } from "vitest";
import type { AndroidAvd, AndroidDevice, RunConfig } from "@/platform/ipc";
import {
  androidDeviceFor,
  avdTargetId,
  currentAndroidTarget,
  deviceLabel,
  selectAndroidTarget,
  useAndroidDevices,
} from "./androidDevices";

const dev = (serial: string, state = "device", model: string | null = "Pixel_9"): AndroidDevice => ({
  serial,
  state,
  model,
  product: null,
  device: null,
  transportId: null,
});

const avd = (name: string, displayName = name.replace(/_/g, " ")): AndroidAvd => ({
  name,
  displayName,
  apiLevel: "android-36",
  abi: "arm64-v8a",
  deviceName: "pixel_9",
});

const config = (params?: Record<string, string>): RunConfig => ({
  id: "android:app",
  name: "app",
  kind: "android",
  command: "",
  args: [],
  cwd: null,
  env: {},
  detected: true,
  isTest: false,
  debugAdapter: null,
  params,
});

afterEach(() => {
  localStorage.clear();
  useAndroidDevices.setState({
    root: null,
    devices: [],
    avds: [],
    loaded: false,
    error: null,
    preferred: null,
    busy: null,
  });
});

describe("androidDevices", () => {
  it("picks preferred target, else online device, else first AVD", () => {
    useAndroidDevices.setState({
      root: "/p",
      devices: [dev("emulator-5554", "offline", "Pixel_8"), dev("USB123", "device", "Pixel_9")],
      avds: [avd("Pixel_9_API_36", "Pixel 9 API 36")],
      loaded: true,
      preferred: null,
    });
    expect(currentAndroidTarget()?.id).toBe("USB123");
    expect(deviceLabel(dev("USB123", "device", "Pixel_9"))).toBe("Pixel 9");

    selectAndroidTarget(avdTargetId("Pixel_9_API_36"));
    expect(currentAndroidTarget()?.id).toBe("avd:Pixel_9_API_36");
    expect(androidDeviceFor(config())).toBe("avd:Pixel_9_API_36");
    expect(androidDeviceFor(config({ device: "PINNED" }))).toBe("PINNED");

    useAndroidDevices.setState({ devices: [], preferred: "GONE" });
    expect(currentAndroidTarget()?.id).toBe("avd:Pixel_9_API_36");
  });
});
