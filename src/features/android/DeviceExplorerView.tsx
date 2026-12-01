/**
 * Android Device Explorer tool window: browse device files and debuggable app private storage
 * (`/data/data/<pkg>/` via `run-as`), upload/download/create/delete files, open text files in the
 * editor, and double-click `.db` / `.sqlite` files to query them directly in OpenIDEA's Database
 * tool window.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import { executeAction } from "@/platform/actions";
import { useBuildModel } from "@/platform/buildModel";
import { useTx } from "@/platform/i18n";
import { call, commands, isTauri, type DeviceFileEntry } from "@/platform/ipc";
import { EmptyState, Icon, IconButton, Input, Select, T, showContextMenu, type MenuItem } from "@/ui";
import { deviceLabel, refreshAndroidDevices, useAndroidDevices } from "@/workbench/androidDevices";
import { androidModulesOf } from "@/workbench/androidVariants";
import { editorService, notifications } from "@/workbench/contributions";
import { promptInput } from "@/workbench/inputDialogs";
import { confirm } from "@/workbench/messages";
import { isEditableDeviceTextFile, trackDeviceEdit } from "./deviceSync";
import styles from "./DeviceExplorer.module.css";

const SQLITE_EXTS = [".db", ".sqlite", ".sqlite3", ".db3"];

function isSqliteFile(name: string): boolean {
  const lower = name.toLowerCase();
  return SQLITE_EXTS.some((ext) => lower.endsWith(ext));
}

function parentPath(path: string): string {
  const trimmed = path.replace(/\/+$/, "");
  if (!trimmed || trimmed === "/") return "/";
  const idx = trimmed.lastIndexOf("/");
  return idx <= 0 ? "/" : trimmed.slice(0, idx);
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

export function DeviceExplorerView() {
  const tx = useTx();
  const buildModel = useBuildModel((s) => s.model);
  const devices = useAndroidDevices((s) => s.devices);
  const onlineDevices = useMemo(() => devices.filter((d) => d.state === "device"), [devices]);

  const projectPackages = useMemo(() => {
    const pkgs = new Set<string>();
    for (const mod of androidModulesOf(buildModel)) {
      if (mod.info.applicationId) pkgs.add(mod.info.applicationId);
      for (const v of mod.info.variants ?? []) {
        if (v.applicationId) pkgs.add(v.applicationId);
      }
    }
    return [...pkgs];
  }, [buildModel]);

  const [serial, setSerial] = useState<string | null>(null);
  const [runAsPkg, setRunAsPkg] = useState<string>("");
  const [debuggablePkgs, setDebuggablePkgs] = useState<string[]>([]);
  const [path, setPath] = useState<string>("/sdcard");
  const [draftPath, setDraftPath] = useState<string>("/sdcard");
  const [entries, setEntries] = useState<DeviceFileEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);

  const activeSerial = useMemo(() => {
    if (serial && onlineDevices.some((d) => d.serial === serial)) return serial;
    return onlineDevices[0]?.serial ?? null;
  }, [serial, onlineDevices]);

  const allPackages = useMemo(() => {
    const set = new Set<string>([...projectPackages, ...debuggablePkgs]);
    return [...set].sort();
  }, [projectPackages, debuggablePkgs]);

  useEffect(() => {
    void refreshAndroidDevices();
  }, []);

  useEffect(() => {
    if (!activeSerial || !isTauri()) return;
    void call(commands.androidDebuggableProcesses(activeSerial))
      .then((procs) => setDebuggablePkgs(procs.map((p) => p.name)))
      .catch(() => setDebuggablePkgs([]));
  }, [activeSerial]);

  useEffect(() => {
    if (!activeSerial || !isTauri()) return;
    let active = true;
    void call(commands.androidDeviceFsList(activeSerial, path, runAsPkg || null))
      .then((list) => {
        if (!active) return;
        setEntries(list);
        setError(null);
      })
      .catch((e: unknown) => {
        if (!active) return;
        setEntries([]);
        setError(errorText(e));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [activeSerial, path, runAsPkg, reloadTick]);

  const reload = useCallback(() => {
    setLoading(true);
    setReloadTick((n) => n + 1);
  }, []);

  const navigate = (nextPath: string, nextPkg = runAsPkg) => {
    setLoading(true);
    setPath(nextPath);
    setDraftPath(nextPath);
    if (nextPkg !== runAsPkg) setRunAsPkg(nextPkg);
  };

  const handleOpenEntry = async (entry: DeviceFileEntry) => {
    if (entry.isDir) {
      navigate(entry.path);
      return;
    }
    if (!activeSerial) return;
    try {
      const localPath = await call(commands.androidDeviceFsPull(activeSerial, entry.path, null, runAsPkg || null));
      if (isSqliteFile(entry.name)) {
        await executeAction("db.openSqliteFile", {
          path: localPath,
          name: `${entry.name} (${activeSerial})`,
        });
        notifications().notify({
          group: "android",
          level: "info",
          title: "Opened device SQLite database",
          body: entry.path,
        });
      } else {
        if (isEditableDeviceTextFile(entry.name)) {
          trackDeviceEdit(localPath, {
            serial: activeSerial,
            remotePath: entry.path,
            runAsPackage: runAsPkg || null,
          });
        }
        await editorService().openFile(localPath, { focus: true });
        if (isEditableDeviceTextFile(entry.name)) {
          notifications().notify({
            group: "android",
            level: "info",
            title: "Opened device file (auto-sync on save)",
            body: entry.path,
          });
        }
      }
    } catch (e) {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Could not open device file",
        body: errorText(e),
      });
    }
  };

  const handleDownload = async (entry: DeviceFileEntry) => {
    if (!activeSerial || entry.isDir) return;
    try {
      const { save } = await import("@/platform/dialog");
      const chosen = await save({ defaultPath: entry.name });
      if (!chosen) return;
      await call(commands.androidDeviceFsPull(activeSerial, entry.path, chosen, runAsPkg || null));
      notifications().notify({
        group: "android",
        level: "info",
        title: "File downloaded from device",
        body: chosen,
      });
    } catch (e) {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Could not download device file",
        body: errorText(e),
      });
    }
  };

  const handleUpload = async () => {
    if (!activeSerial) return;
    try {
      const { open } = await import("@/platform/dialog");
      const picked = await open({ multiple: false, directory: false });
      const localPath = Array.isArray(picked) ? picked[0] : picked;
      if (!localPath) return;
      const base = localPath.split(/[\\/]/).pop() || "upload";
      const remotePath = path === "/" ? `/${base}` : `${path.replace(/\/+$/, "")}/${base}`;
      await call(commands.androidDeviceFsPush(activeSerial, localPath, remotePath, runAsPkg || null));
      notifications().notify({
        group: "android",
        level: "info",
        title: "File uploaded to device",
        body: remotePath,
      });
      reload();
    } catch (e) {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Could not upload file to device",
        body: errorText(e),
      });
    }
  };

  const handleNewFolder = async () => {
    if (!activeSerial) return;
    const name = await promptInput({
      title: "New Folder on Device",
      label: "Folder name:",
      placeholder: "backup",
    });
    if (!name) return;
    const target = path === "/" ? `/${name}` : `${path.replace(/\/+$/, "")}/${name}`;
    try {
      await call(commands.androidDeviceFsMkdir(activeSerial, target, runAsPkg || null));
      reload();
    } catch (e) {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Could not create folder on device",
        body: errorText(e),
      });
    }
  };

  const handleRename = async (entry: DeviceFileEntry) => {
    if (!activeSerial) return;
    const nextName = await promptInput({
      title: "Rename on Device",
      label: "New name:",
      initial: entry.name,
    });
    if (!nextName || nextName === entry.name) return;
    if (nextName.includes("/")) return;
    const parent = parentPath(entry.path);
    const nextPath = parent === "/" ? `/${nextName}` : `${parent}/${nextName}`;
    try {
      await call(commands.androidDeviceFsRename(activeSerial, entry.path, nextPath, runAsPkg || null));
      reload();
    } catch (e) {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Could not rename device entry",
        body: errorText(e),
      });
    }
  };

  const handleDelete = async (entry: DeviceFileEntry) => {
    if (!activeSerial) return;
    const name = entry.name;
    const ok = await confirm({
      title: "Delete on Device",
      message: tx`Delete "${name}" from ${activeSerial}?`,
      ok: "Delete",
    });
    if (!ok) return;
    try {
      await call(commands.androidDeviceFsDelete(activeSerial, entry.path, runAsPkg || null));
      reload();
    } catch (e) {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Could not delete device entry",
        body: errorText(e),
      });
    }
  };

  const rowMenu = (entry: DeviceFileEntry): MenuItem[] => {
    const items: MenuItem[] = [
      {
        label: entry.isDir ? "Open Folder" : isSqliteFile(entry.name) ? "Open in Database Tool" : "Open in Editor",
        run: () => void handleOpenEntry(entry),
      },
    ];
    if (!entry.isDir) {
      items.push({ label: "Save As…", run: () => void handleDownload(entry) });
    }
    items.push(
      { label: "Rename…", run: () => void handleRename(entry) },
      { label: "Copy Path", run: () => void navigator.clipboard?.writeText(entry.path) },
      { kind: "separator" },
      { label: "Delete", danger: true, run: () => void handleDelete(entry) },
    );
    return items;
  };

  const jumpAppSubdir = (subdir: string) => {
    const pkg = runAsPkg || allPackages[0] || "";
    if (!pkg) return;
    const target = subdir ? `/data/data/${pkg}/${subdir}` : `/data/data/${pkg}`;
    navigate(target, pkg);
  };

  return (
    <div className={styles.root}>
      <div className={styles.toolbar}>
        <Select
          className={styles.selectDevice}
          aria-label="Device"
          placeholder="No devices"
          value={activeSerial}
          options={onlineDevices.map((d) => ({ value: d.serial, verbatim: true, label: deviceLabel(d) }))}
          onChange={(val) => setSerial(val)}
        />
        <Select
          className={styles.selectPkg}
          aria-label="App package (run-as)"
          placeholder="No run-as (public)"
          value={runAsPkg}
          options={[
            { value: "", label: "Public storage (no run-as)" },
            ...allPackages.map((pkg) => ({ value: pkg, verbatim: true, label: pkg })),
          ]}
          onChange={(val) => {
            setRunAsPkg(val);
            if (val) {
              const root = `/data/data/${val}`;
              setPath(root);
              setDraftPath(root);
            } else {
              setPath("/sdcard");
              setDraftPath("/sdcard");
            }
          }}
        />
        <IconButton
          icon="plus"
          title="New folder"
          size="small"
          disabled={!activeSerial || loading}
          onClick={() => void handleNewFolder()}
        />
        <IconButton
          icon="export"
          title="Upload file to device"
          size="small"
          disabled={!activeSerial || loading}
          onClick={() => void handleUpload()}
        />
        <IconButton icon="refresh" title="Refresh" size="small" disabled={!activeSerial || loading} onClick={reload} />
      </div>

      <div className={styles.pathBar}>
        <button
          type="button"
          className={styles.chip}
          disabled={!activeSerial || path === "/"}
          onClick={() => navigate(parentPath(path))}
        >
          ..
        </button>
        <Input
          className={styles.pathInput}
          aria-label="Device path"
          value={draftPath}
          onChange={(e) => setDraftPath(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && draftPath.trim()) navigate(draftPath.trim());
          }}
        />
      </div>

      <div className={styles.bookmarks}>
        <button
          type="button"
          className={styles.chip}
          disabled={!activeSerial || (!runAsPkg && !allPackages.length)}
          onClick={() => jumpAppSubdir("")}
        >
          <T>App Data</T>
        </button>
        <button
          type="button"
          className={styles.chip}
          disabled={!activeSerial || (!runAsPkg && !allPackages.length)}
          onClick={() => jumpAppSubdir("databases")}
        >
          databases
        </button>
        <button
          type="button"
          className={styles.chip}
          disabled={!activeSerial || (!runAsPkg && !allPackages.length)}
          onClick={() => jumpAppSubdir("shared_prefs")}
        >
          shared_prefs
        </button>
        <button
          type="button"
          className={styles.chip}
          disabled={!activeSerial || (!runAsPkg && !allPackages.length)}
          onClick={() => jumpAppSubdir("files")}
        >
          files
        </button>
        <button
          type="button"
          className={styles.chip}
          disabled={!activeSerial}
          onClick={() => navigate("/sdcard/Download", "")}
        >
          /sdcard/Download
        </button>
      </div>

      {error && <div className={styles.errorBar}>{error}</div>}

      <div className={styles.scroll}>
        {!activeSerial ? (
          <EmptyState title="No connected Android devices">
            <span>
              <T>Connect an Android device or start an emulator to browse device files.</T>
            </span>
          </EmptyState>
        ) : entries.length === 0 && !loading ? (
          <EmptyState title="Empty directory">
            <span>
              <T>Double-click folders to navigate, or double-click .db / .sqlite files to query them.</T>
            </span>
          </EmptyState>
        ) : (
          <table className={styles.table}>
            <thead>
              <tr>
                <th>
                  <T>Name</T>
                </th>
                <th>
                  <T>Size</T>
                </th>
                <th>
                  <T>Modified</T>
                </th>
              </tr>
            </thead>
            <tbody>
              {entries.map((entry) => (
                <tr
                  key={entry.path}
                  onDoubleClick={() => void handleOpenEntry(entry)}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    showContextMenu({ clientX: e.clientX, clientY: e.clientY }, rowMenu(entry));
                  }}
                >
                  <td>
                    <div className={styles.nameCell}>
                      <Icon name={entry.isDir ? "folder" : isSqliteFile(entry.name) ? "database" : "file"} size={14} />
                      <span className={styles.nameText}>{entry.name}</span>
                    </div>
                  </td>
                  <td className={styles.mono}>{entry.isDir ? "" : formatSize(entry.size)}</td>
                  <td className={styles.mono}>{entry.modified}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}
