/**
 * Tracks temporary local files pulled from an Android device by Device Explorer and automatically
 * pushes changes back to the device whenever the user saves the file in the editor.
 */
import { onEditorEvent } from "@/editor/api";
import { call, commands } from "@/platform/ipc";
import { notifications } from "@/workbench/contributions";

export interface SyncedDeviceFile {
  serial: string;
  remotePath: string;
  runAsPackage: string | null;
}

const TEXT_EXTENSIONS = new Set([
  "xml",
  "json",
  "txt",
  "log",
  "properties",
  "ini",
  "cfg",
  "conf",
  "yaml",
  "yml",
  "toml",
  "csv",
  "html",
  "css",
  "js",
  "md",
  "sh",
]);

const tracked = new Map<string, SyncedDeviceFile>();

function normPath(p: string): string {
  return p.replace(/\\/g, "/");
}

/** Whether `fileName` is a plain-text format suitable for edit-and-sync-back to the device. */
export function isEditableDeviceTextFile(fileName: string): boolean {
  const dot = fileName.lastIndexOf(".");
  if (dot < 0) return false;
  return TEXT_EXTENSIONS.has(fileName.slice(dot + 1).toLowerCase());
}

/** Registers `localPath` so saving it in the editor automatically pushes back to `target.remotePath`. */
export function trackDeviceEdit(localPath: string, target: SyncedDeviceFile): void {
  tracked.set(normPath(localPath), target);
}

/** Subscribes to editor save/close events for tracked device files. */
export function registerDeviceEditSync(): () => void {
  return onEditorEvent((e) => {
    if (e.type === "docClosed") {
      tracked.delete(normPath(e.path));
      return;
    }
    if (e.type !== "docSaved") return;
    const key = normPath(e.path);
    const target = tracked.get(key);
    if (!target) return;
    void call(commands.androidDeviceFsPush(target.serial, e.path, target.remotePath, target.runAsPackage))
      .then(() => {
        notifications().notify({
          group: "android",
          level: "info",
          title: "Synced changes back to device",
          body: target.remotePath,
        });
      })
      .catch((err) => {
        notifications().notify({
          group: "android",
          level: "error",
          title: "Could not sync file back to device",
          body: err instanceof Error ? err.message : String(err),
        });
      });
  });
}
