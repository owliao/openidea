/**
 * Debug for an Android App configuration: launches the APK suspended (`am start -D`), waits for
 * the run task's `OPENIDEA_ANDROID_JDWP=<serial>|<port>|<pid>|<pkg>` marker after `adb forward`,
 * attaches OpenIDEA's Java/Kotlin JDWP debugger, and removes the port forward when the session ends.
 */
import { executeAction } from "@/platform/actions";
import { call, commands, onIdeEvent, type AttachableProcess, type RunConfig } from "@/platform/ipc";
import { startRun } from "./store";

const JDWP_READY_PREFIX = "OPENIDEA_ANDROID_JDWP=";

export interface AndroidJdwpTarget {
  serial: string;
  port: number;
  pid: number;
  pkg: string;
}

/** Parses `OPENIDEA_ANDROID_JDWP=<serial>|<port>|<pid>|<pkg>` emitted by `ide_run::android`. */
export function parseJdwpReady(line: string): AndroidJdwpTarget | null {
  const trimmed = line.trim();
  if (!trimmed.startsWith(JDWP_READY_PREFIX)) return null;
  const parts = trimmed.slice(JDWP_READY_PREFIX.length).split("|");
  if (parts.length < 4) return null;
  const serial = parts[0]!.trim();
  const port = Number(parts[1]);
  const pid = Number(parts[2]);
  const pkg = parts.slice(3).join("|").trim();
  if (!serial || !Number.isInteger(port) || port <= 0 || !Number.isInteger(pid) || pid <= 0) return null;
  return { serial, port, pid, pkg };
}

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

export async function debugAndroidApp(config: RunConfig, show?: boolean): Promise<void> {
  let runId: number | null = null;
  let pending: AndroidJdwpTarget | null = null;
  let attached = false;

  const attach = (target: AndroidJdwpTarget) => {
    attached = true;
    scheduleForwardCleanup(target.serial, target.port);
    const attachable: AttachableProcess = {
      pid: target.pid,
      name: target.pkg || config.name,
      commandLine: `adb -s ${target.serial} forward tcp:${target.port} jdwp:${target.pid}`,
      kind: "java",
      adapter: "java-debug",
      host: "127.0.0.1",
      port: target.port,
    };
    void executeAction("debug.attach", { attachable, process: runId, runConfig: config, show });
  };

  const session = await startRun(config, undefined, undefined, {
    launch: { ...config, params: { ...config.params, waitForDebugger: "1" } },
    show,
    onLine: (line) => {
      const target = attached || pending !== null ? null : parseJdwpReady(line);
      if (!target) return;
      if (runId === null) pending = target;
      else attach(target);
    },
  });
  runId = session?.runId ?? null;
  if (runId !== null && pending !== null && !attached) attach(pending);
}
