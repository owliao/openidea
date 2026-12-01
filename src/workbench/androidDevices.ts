/**
 * Connected Android devices and configured AVDs for an Android project's window, and which target
 * Android launches use. Lives in `workbench/` so the Run feature, Logcat and Android panels share
 * it without cross-feature imports (mirrors `iosSimulators.ts`).
 */
import { create } from "zustand";
import { tx } from "@/platform/i18n";
import { call, commands, isTauri, type AndroidAvd, type AndroidDevice, type RunConfig } from "@/platform/ipc";
import { notifications } from "./contributions";

const SELECTED_KEY = "openidea.android.device:";
export const AVD_PREFIX = "avd:";

export type AndroidTarget =
  | { kind: "device"; id: string; label: string; device: AndroidDevice }
  | { kind: "avd"; id: string; label: string; avd: AndroidAvd };

interface AndroidDevicesState {
  devices: AndroidDevice[];
  avds: AndroidAvd[];
  loaded: boolean;
  error: string | null;
  /** Chosen target id: a device `serial`, or `avd:<name>`. */
  preferred: string | null;
  root: string | null;
  /** Target id currently starting or stopping. */
  busy: string | null;
}

export const useAndroidDevices = create<AndroidDevicesState>(() => ({
  devices: [],
  avds: [],
  loaded: false,
  error: null,
  preferred: null,
  root: null,
  busy: null,
}));

export function avdTargetId(name: string): string {
  return `${AVD_PREFIX}${name}`;
}

export function avdNameOfTarget(id: string): string | null {
  return id.startsWith(AVD_PREFIX) ? id.slice(AVD_PREFIX.length) : null;
}

export function deviceLabel(device: AndroidDevice): string {
  const model = device.model?.trim();
  return model ? model.replace(/_/g, " ") : device.serial;
}

export function isEmulatorSerial(serial: string): boolean {
  return serial.startsWith("emulator-");
}

function storedTarget(root: string): string | null {
  try {
    return localStorage.getItem(SELECTED_KEY + root);
  } catch {
    return null;
  }
}

/** The active target: preferred while present, else first online device, else first AVD. */
export function currentAndroidTarget(state = useAndroidDevices.getState()): AndroidTarget | null {
  const { devices, avds, preferred } = state;
  if (preferred) {
    const dev = devices.find((d) => d.serial === preferred);
    if (dev) return { kind: "device", id: dev.serial, label: deviceLabel(dev), device: dev };
    const avdName = avdNameOfTarget(preferred);
    if (avdName) {
      const avd = avds.find((a) => a.name === avdName);
      if (avd) return { kind: "avd", id: avdTargetId(avd.name), label: avd.displayName, avd };
    }
  }
  const online = devices.find((d) => d.state === "device") ?? devices[0];
  if (online) return { kind: "device", id: online.serial, label: deviceLabel(online), device: online };
  const firstAvd = avds[0];
  if (firstAvd) return { kind: "avd", id: avdTargetId(firstAvd.name), label: firstAvd.displayName, avd: firstAvd };
  return null;
}

/** Target id (`serial` or `avd:<name>`) to launch `rc` on: pinned param or toolbar selection. */
export function androidDeviceFor(rc: RunConfig): string | null {
  return rc.params?.device?.trim() || currentAndroidTarget()?.id || null;
}

/** Re-queries `adb devices` and configured AVDs. */
export async function refreshAndroidDevices() {
  const root = useAndroidDevices.getState().root;
  if (!isTauri()) {
    if (useAndroidDevices.getState().root === root) {
      useAndroidDevices.setState({ devices: [], avds: [], loaded: true, error: null });
    }
    return;
  }
  const [devicesResult, avdsResult] = await Promise.all([
    call(commands.androidDevices()).then(
      (list) => ({ list, error: null as string | null }),
      (e: unknown) => ({ list: [] as AndroidDevice[], error: e instanceof Error ? e.message : String(e) }),
    ),
    call(commands.androidAvds()).catch(() => [] as AndroidAvd[]),
  ]);
  if (useAndroidDevices.getState().root !== root) return;
  useAndroidDevices.setState({
    devices: devicesResult.list,
    avds: avdsResult,
    loaded: true,
    error: devicesResult.error && !avdsResult.length ? devicesResult.error : null,
  });
}

/** Loads Android targets for `root` until the disposer runs. */
export function watchAndroidDevices(root: string): () => void {
  useAndroidDevices.setState({
    root,
    preferred: storedTarget(root),
    devices: [],
    avds: [],
    loaded: false,
    error: null,
    busy: null,
  });
  void refreshAndroidDevices();
  return () =>
    useAndroidDevices.setState({
      root: null,
      devices: [],
      avds: [],
      loaded: false,
      error: null,
      busy: null,
    });
}

export function selectAndroidTarget(id: string) {
  const { root } = useAndroidDevices.getState();
  useAndroidDevices.setState({ preferred: id });
  try {
    if (root) localStorage.setItem(SELECTED_KEY + root, id);
  } catch {
    // Ignore storage errors.
  }
}

export async function launchAndroidAvd(avd: AndroidAvd, coldBoot = false) {
  const targetId = avdTargetId(avd.name);
  const name = avd.displayName;
  useAndroidDevices.setState({ busy: targetId });
  try {
    await call(commands.androidAvdLaunch(avd.name, coldBoot));
    selectAndroidTarget(targetId);
    notifications().notify({ title: tx`Starting ${name}…`, level: "info" });
  } catch (e) {
    notifications().notify({
      title: tx`Could not start ${name}`,
      body: e instanceof Error ? e.message : String(e),
      level: "error",
    });
  } finally {
    if (useAndroidDevices.getState().busy === targetId) useAndroidDevices.setState({ busy: null });
    void refreshAndroidDevices();
  }
}

export async function stopAndroidEmulator(device: AndroidDevice) {
  const label = deviceLabel(device);
  useAndroidDevices.setState({ busy: device.serial });
  try {
    await call(commands.androidEmulatorStop(device.serial));
  } catch (e) {
    notifications().notify({
      title: tx`Could not stop ${label}`,
      body: e instanceof Error ? e.message : String(e),
      level: "error",
    });
  } finally {
    if (useAndroidDevices.getState().busy === device.serial) useAndroidDevices.setState({ busy: null });
    void refreshAndroidDevices();
  }
}
