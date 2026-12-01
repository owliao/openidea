/**
 * "Attach Debugger to Android Process" action: lets the developer pick an online Android device
 * and one of its live JDWP-debuggable processes, forwards JDWP via `adb`, and attaches the Java /
 * Kotlin debugger.
 */
import { executeAction } from "@/platform/actions";
import { tx } from "@/platform/i18n";
import { call, commands, isTauri, onIdeEvent, type AttachableProcess } from "@/platform/ipc";
import { currentAndroidTarget, deviceLabel, useAndroidDevices } from "@/workbench/androidDevices";
import { notifications } from "@/workbench/contributions";
import { pickItems } from "@/workbench/inputDialogs";

function scheduleForwardCleanup(serial: string, port: number) {
  let cleaned = false;
  const unsub = onIdeEvent("debug", (ev) => {
    if (cleaned) return;
    if (ev.event.kind === "terminated" || ev.event.kind === "exited") {
      cleaned = true;
      unsub();
      void call(commands.androidRemoveForward(serial, port)).catch(() => {});
    }
  });
}

export async function attachDebuggerToAndroidProcess(): Promise<void> {
  if (!isTauri()) return;
  try {
    const devices = (await call(commands.androidDevices())).filter((d) => d.state === "device");
    if (!devices.length) {
      notifications().notify({ title: tx("No online Android devices found"), level: "warning" });
      return;
    }

    let serial: string | null = null;
    if (devices.length === 1) {
      serial = devices[0]!.serial;
    } else {
      const current = currentAndroidTarget(useAndroidDevices.getState());
      const picked = await pickItems({
        title: tx("Select Android Device"),
        multiple: false,
        items: devices.map((d) => {
          const name = d.serial;
          return {
            key: d.serial,
            label: deviceLabel(d),
            description: current?.id === d.serial ? tx`${name} (active)` : d.serial,
          };
        }),
      });
      serial = picked?.[0] ?? null;
    }
    if (!serial) return;

    const procs = await call(commands.androidDebuggableProcesses(serial));
    if (!procs.length) {
      notifications().notify({
        title: tx`No debuggable Android processes found on ${serial}`,
        level: "warning",
      });
      return;
    }

    const picked = await pickItems({
      title: tx("Select Android Process to Debug"),
      multiple: false,
      items: procs.map((p) => ({
        key: String(p.pid),
        label: p.name,
        description: tx`PID ${p.pid}`,
      })),
    });
    const pid = picked?.[0] ? Number(picked[0]) : null;
    if (!pid) return;
    const proc = procs.find((p) => p.pid === pid);

    const port = await call(commands.androidForwardJdwp(serial, pid));
    scheduleForwardCleanup(serial, port);

    const attachable: AttachableProcess = {
      pid,
      name: proc?.name ?? `PID ${pid}`,
      commandLine: `adb -s ${serial} forward tcp:${port} jdwp:${pid}`,
      kind: "java",
      adapter: "java-debug",
      host: "127.0.0.1",
      port,
    };
    await executeAction("debug.attach", { attachable, show: true });
  } catch (e) {
    notifications().notify({
      title: tx("Could not attach debugger to Android process"),
      body: e instanceof Error ? e.message : String(e),
      level: "error",
    });
  }
}
