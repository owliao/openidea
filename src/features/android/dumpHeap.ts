/**
 * "Dump Android App Heap (HPROF)" action: picks an online Android device and debuggable app
 * process, captures an ART `.hprof` snapshot via `adb shell am dumpheap`, pulls it locally,
 * and opens it directly in OpenIDEA's Heap Dump analyzer.
 */
import { tx } from "@/platform/i18n";
import { call, commands, isTauri } from "@/platform/ipc";
import { currentAndroidTarget, deviceLabel, useAndroidDevices } from "@/workbench/androidDevices";
import { editorService, notifications } from "@/workbench/contributions";
import { pickItems } from "@/workbench/inputDialogs";

export async function dumpAndroidHeap(): Promise<void> {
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
      title: tx("Select Android Process for Heap Dump"),
      multiple: false,
      items: procs.map((p) => ({
        key: String(p.pid),
        label: p.name,
        description: tx`PID ${p.pid}`,
      })),
    });
    const pid = picked?.[0];
    if (!pid) return;
    const proc = procs.find((p) => String(p.pid) === pid);
    const procName = proc?.name ?? pid;

    notifications().notify({
      group: "android",
      level: "info",
      title: tx`Dumping heap for ${procName}…`,
    });

    const path = await call(commands.androidDumpHeap(serial, pid));
    await editorService().openFile(path, { focus: true });
    notifications().notify({
      group: "android",
      level: "info",
      title: "Android heap dump opened",
      body: path,
    });
  } catch (e) {
    notifications().notify({
      group: "android",
      level: "error",
      title: "Could not capture Android heap dump",
      body: e instanceof Error ? e.message : String(e),
    });
  }
}
