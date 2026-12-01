/**
 * Android Device Manager tool window: manage connected USB / Wi-Fi devices (including Android 11+
 * wireless pairing & quick controls) and local Android Virtual Devices (start, cold boot, stop,
 * wipe data, create, delete).
 */
import { useCallback, useEffect, useState } from "react";
import clsx from "clsx";
import { useTx } from "@/platform/i18n";
import {
  call,
  commands,
  isTauri,
  type AndroidDeviceProps,
  type AndroidMdnsService,
  type AndroidQuickControl,
  type AndroidSystemImage,
} from "@/platform/ipc";
import { Dialog, EmptyState, IconButton, Input, Select, T } from "@/ui";
import {
  currentAndroidTarget,
  deviceLabel,
  isEmulatorSerial,
  refreshAndroidDevices,
  selectAndroidTarget,
  useAndroidDevices,
} from "@/workbench/androidDevices";
import { editorService, notifications } from "@/workbench/contributions";
import { promptInput } from "@/workbench/inputDialogs";
import { confirm } from "@/workbench/messages";
import { DeviceLivePreview } from "./DeviceLivePreview";
import styles from "./DeviceManager.module.css";

type TabKind = "devices" | "virtual" | "preview";

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function isWirelessSerial(serial: string): boolean {
  return serial.includes(":") && !serial.startsWith("emulator-");
}

export function DeviceManagerView() {
  const tx = useTx();
  const devicesState = useAndroidDevices();
  const { devices, avds, loaded } = devicesState;
  const selected = currentAndroidTarget(devicesState);
  const [refreshing, setRefreshing] = useState(false);

  const [tab, setTab] = useState<TabKind>("devices");
  const [previewSerial, setPreviewSerial] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [propsMap, setPropsMap] = useState<Record<string, AndroidDeviceProps>>({});
  const [darkState, setDarkState] = useState<Record<string, boolean>>({});
  const [boundsState, setBoundsState] = useState<Record<string, boolean>>({});
  const [recordingState, setRecordingState] = useState<Record<string, boolean>>({});
  const [fontScaleState, setFontScaleState] = useState<Record<string, string>>({});

  // Pair Wi-Fi dialog state.
  const [pairOpen, setPairOpen] = useState(false);
  const [pairHostPort, setPairHostPort] = useState("");
  const [pairCode, setPairCode] = useState("");
  const [mdnsServices, setMdnsServices] = useState<AndroidMdnsService[]>([]);

  // Create AVD dialog state.
  const [createOpen, setCreateOpen] = useState(false);
  const [images, setImages] = useState<AndroidSystemImage[]>([]);
  const [avdName, setAvdName] = useState("");
  const [avdImage, setAvdImage] = useState<string | null>(null);
  const [avdProfile, setAvdProfile] = useState("pixel_8");

  const loadProps = useCallback((serials: readonly string[]) => {
    if (!isTauri() || !serials.length) return;
    for (const serial of serials) {
      void call(commands.androidDeviceProps(serial))
        .then((props) => setPropsMap((prev) => ({ ...prev, [serial]: props })))
        .catch(() => {});
    }
  }, []);

  const syncDevices = useCallback(async () => {
    await refreshAndroidDevices();
    const online = useAndroidDevices
      .getState()
      .devices.filter((d) => d.state === "device")
      .map((d) => d.serial);
    loadProps(online);
  }, [loadProps]);

  const handleRefresh = useCallback(() => {
    setRefreshing(true);
    void syncDevices().finally(() => setRefreshing(false));
  }, [syncDevices]);

  useEffect(() => {
    void syncDevices();
  }, [syncDevices]);

  const runAction = async (key: string, fn: () => Promise<void>) => {
    setBusy(key);
    try {
      await fn();
    } catch (e) {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Android device action failed",
        body: errorText(e),
      });
    } finally {
      setBusy(null);
    }
  };

  const handleQuickControl = (serial: string, control: AndroidQuickControl) =>
    runAction(`ctl:${serial}`, async () => {
      await call(commands.androidDeviceQuickControl(serial, control));
    });

  const handleScreenshot = (serial: string) =>
    runAction(`cap:${serial}`, async () => {
      const path = await call(commands.androidScreencap(serial));
      await editorService().openFile(path, { focus: true });
      notifications().notify({
        group: "android",
        level: "info",
        title: "Screenshot captured",
        body: path,
      });
    });

  const handlePairSubmit = () =>
    runAction("pair", async () => {
      const msg = await call(commands.androidAdbPair(pairHostPort.trim(), pairCode.trim()));
      setPairOpen(false);
      setPairHostPort("");
      setPairCode("");
      notifications().notify({
        group: "android",
        level: "info",
        title: "Wi-Fi pairing succeeded",
        body: msg,
      });
      handleRefresh();
    });

  const handleConnectWifi = async () => {
    const hostPort = await promptInput({
      title: "Connect Android Device Over Wi-Fi",
      label: "IP address and port:",
      placeholder: "192.168.1.10:5555",
    });
    if (!hostPort) return;
    await runAction("connect", async () => {
      const msg = await call(commands.androidAdbConnect(hostPort));
      notifications().notify({
        group: "android",
        level: "info",
        title: "Connected to Android device",
        body: msg,
      });
      handleRefresh();
    });
  };

  const openCreateDialog = async () => {
    setCreateOpen(true);
    setAvdName("");
    if (isTauri()) {
      const list = await call(commands.androidAvdSystemImages()).catch(() => []);
      setImages(list);
      setAvdImage(list[0]?.id ?? null);
    }
  };

  const openPairDialog = async () => {
    setPairOpen(true);
    if (!isTauri()) return;
    try {
      const list = await call(commands.androidMdnsServices());
      setMdnsServices(list);
    } catch {
      setMdnsServices([]);
    }
  };

  const handleToggleScreenRecord = (serial: string) =>
    runAction(`rec:${serial}`, async () => {
      if (recordingState[serial]) {
        const savedPath = await call(commands.androidScreenrecordStop(serial));
        setRecordingState((prev) => ({ ...prev, [serial]: false }));
        notifications().notify({
          group: "android",
          level: "info",
          title: "Screen recording saved",
          body: savedPath,
        });
      } else {
        await call(commands.androidScreenrecordStart(serial));
        setRecordingState((prev) => ({ ...prev, [serial]: true }));
        notifications().notify({
          group: "android",
          level: "info",
          title: "Screen recording started",
          body: serial,
        });
      }
    });

  const handleCycleFontScale = (serial: string) => {
    const scales = ["0.85", "1.0", "1.15", "1.3"];
    const cur = fontScaleState[serial] ?? "1.0";
    const next = scales[(scales.indexOf(cur) + 1) % scales.length]!;
    setFontScaleState((prev) => ({ ...prev, [serial]: next }));
    void handleQuickControl(serial, { kind: "fontScale", scale: next });
  };

  const handleTcpip = (serial: string) =>
    runAction(`tcpip:${serial}`, async () => {
      const msg = await call(commands.androidAdbTcpip(serial, 5555));
      notifications().notify({
        group: "android",
        level: "info",
        title: "TCP/IP debugging enabled on port 5555",
        body: msg,
      });
    });

  const handleCloneAvd = async (sourceName: string) => {
    const nextName = await promptInput({
      title: "Duplicate Virtual Device",
      label: "New AVD name:",
      initial: `${sourceName}_Copy`,
    });
    if (!nextName) return;
    await runAction(`clone:${sourceName}`, async () => {
      await call(commands.androidAvdClone(sourceName, nextName.trim()));
      notifications().notify({
        group: "android",
        level: "info",
        title: "Virtual device duplicated",
        body: nextName.trim(),
      });
      handleRefresh();
    });
  };

  const handleEditAvdConfig = (name: string) =>
    runAction(`cfg:${name}`, async () => {
      const path = await call(commands.androidAvdConfigPath(name));
      await editorService().openFile(path, { focus: true });
    });

  const handleCreateAvd = () =>
    runAction("create-avd", async () => {
      if (!avdImage) return;
      await call(commands.androidAvdCreate(avdName.trim(), avdImage, avdProfile.trim() || null));
      setCreateOpen(false);
      notifications().notify({
        group: "android",
        level: "info",
        title: "Virtual device created",
        body: avdName.trim(),
      });
      handleRefresh();
    });

  const runningAvdSerial = (name: string): string | null => {
    for (const d of devices) {
      if (d.state !== "device") continue;
      if (propsMap[d.serial]?.avdName === name) return d.serial;
    }
    return null;
  };

  return (
    <div className={styles.root}>
      <div className={styles.toolbar}>
        <div className={styles.tabs} role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "devices"}
            className={clsx(styles.tab, tab === "devices" && styles.tabActive)}
            onClick={() => setTab("devices")}
          >
            <T>Running</T> ({devices.length})
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "virtual"}
            className={clsx(styles.tab, tab === "virtual" && styles.tabActive)}
            onClick={() => setTab("virtual")}
          >
            <T>Virtual</T> ({avds.length})
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "preview"}
            className={clsx(styles.tab, tab === "preview" && styles.tabActive)}
            onClick={() => setTab("preview")}
          >
            <T>Preview</T>
          </button>
        </div>
        <span className={styles.spacer} />
        <IconButton
          icon="plus"
          title="Create Virtual Device…"
          size="small"
          disabled={!isTauri() || busy !== null}
          onClick={() => void openCreateDialog()}
        />
        <IconButton
          icon="external-link"
          title="Connect Wi-Fi Device…"
          size="small"
          disabled={!isTauri() || busy !== null}
          onClick={() => void handleConnectWifi()}
        />
        <button
          type="button"
          className={styles.keyBtn}
          disabled={!isTauri() || busy !== null}
          onClick={() => void openPairDialog()}
        >
          <T>Pair Wi-Fi</T>
        </button>
        <IconButton icon="refresh" title="Refresh devices" size="small" disabled={refreshing} onClick={handleRefresh} />
      </div>

      {tab === "preview" ? (
        <DeviceLivePreview
          devices={devices}
          serial={previewSerial ?? (selected?.kind === "device" ? selected.id : null)}
          onSelectSerial={(next) => {
            setPreviewSerial(next);
            selectAndroidTarget(next);
          }}
          recording={Boolean(
            recordingState[
              previewSerial ??
                (selected?.kind === "device" ? selected.id : (devices.find((d) => d.state === "device")?.serial ?? ""))
            ],
          )}
          onToggleRecord={(s) => void handleToggleScreenRecord(s)}
        />
      ) : (
        <div className={styles.scroll}>
          {tab === "devices" ? (
            devices.length === 0 ? (
              <EmptyState title={!loaded || refreshing ? "Looking for devices…" : "No connected Android devices"}>
                <span>
                  <T>Connect a device over USB, pair over Wi-Fi, or start an AVD from the Virtual tab.</T>
                </span>
              </EmptyState>
            ) : (
              devices.map((d) => {
                const online = d.state === "device";
                const props = propsMap[d.serial];
                const isActive = selected?.kind === "device" && selected.id === d.serial;
                const dark = darkState[d.serial] ?? false;
                const bounds = boundsState[d.serial] ?? false;
                const metaParts = [d.serial];
                if (props?.release) metaParts.push(`Android ${props.release}`);
                if (props?.sdkInt) metaParts.push(`API ${props.sdkInt}`);
                if (props?.abi) metaParts.push(props.abi);
                return (
                  <div key={d.serial} className={clsx(styles.card, isActive && styles.cardActive)}>
                    <div className={styles.cardHeader}>
                      <div className={styles.titleGroup}>
                        <div className={styles.titleRow}>
                          <span className={styles.name}>{deviceLabel(d)}</span>
                          <span className={clsx(styles.badge, online ? styles.badgeOnline : styles.badgeWarn)}>
                            {d.state}
                          </span>
                          {isActive && (
                            <span className={styles.badge}>
                              <T>Active</T>
                            </span>
                          )}
                        </div>
                        <span className={styles.meta}>{metaParts.join(" · ")}</span>
                      </div>
                      <div className={styles.actions}>
                        {online && (
                          <button
                            type="button"
                            className={styles.keyBtn}
                            onClick={() => {
                              setPreviewSerial(d.serial);
                              selectAndroidTarget(d.serial);
                              setTab("preview");
                            }}
                          >
                            <T>Preview</T>
                          </button>
                        )}
                        {online && !isActive && (
                          <button type="button" className={styles.keyBtn} onClick={() => selectAndroidTarget(d.serial)}>
                            <T>Select</T>
                          </button>
                        )}
                        {online && isEmulatorSerial(d.serial) && (
                          <IconButton
                            icon="stop"
                            title="Stop Emulator"
                            size="small"
                            disabled={busy !== null}
                            onClick={() =>
                              void runAction(`stop:${d.serial}`, async () => {
                                await call(commands.androidEmulatorStop(d.serial));
                                handleRefresh();
                              })
                            }
                          />
                        )}
                        {isWirelessSerial(d.serial) && (
                          <IconButton
                            icon="trash"
                            title="Disconnect Wi-Fi Device"
                            size="small"
                            disabled={busy !== null}
                            onClick={() =>
                              void runAction(`disc:${d.serial}`, async () => {
                                await call(commands.androidAdbDisconnect(d.serial));
                                handleRefresh();
                              })
                            }
                          />
                        )}
                      </div>
                    </div>

                    {online && (
                      <div className={styles.controls}>
                        <IconButton
                          icon="image"
                          title="Take Screenshot"
                          size="small"
                          disabled={busy !== null}
                          onClick={() => void handleScreenshot(d.serial)}
                        />
                        <button
                          type="button"
                          className={styles.keyBtn}
                          disabled={busy !== null}
                          onClick={() => void handleToggleScreenRecord(d.serial)}
                        >
                          {recordingState[d.serial] ? <T>Stop Rec</T> : <T>Record</T>}
                        </button>
                        <button
                          type="button"
                          className={styles.keyBtn}
                          title="Cycle device font scale"
                          disabled={busy !== null}
                          onClick={() => handleCycleFontScale(d.serial)}
                        >
                          {fontScaleState[d.serial] ? `${fontScaleState[d.serial]}x` : "1.0x"}
                        </button>
                        {!isEmulatorSerial(d.serial) && !isWirelessSerial(d.serial) && (
                          <button
                            type="button"
                            className={styles.keyBtn}
                            title="Enable wireless ADB on port 5555"
                            disabled={busy !== null}
                            onClick={() => void handleTcpip(d.serial)}
                          >
                            TCP/IP
                          </button>
                        )}
                        <IconButton
                          icon={dark ? "sun" : "moon"}
                          title={dark ? "Switch to Light Mode" : "Switch to Dark Mode"}
                          size="small"
                          pressed={dark}
                          disabled={busy !== null}
                          onClick={() => {
                            const next = !dark;
                            setDarkState((prev) => ({ ...prev, [d.serial]: next }));
                            void handleQuickControl(d.serial, { kind: "darkMode", enabled: next });
                          }}
                        />
                        <IconButton
                          icon="layout"
                          title="Toggle Layout Bounds"
                          size="small"
                          pressed={bounds}
                          disabled={busy !== null}
                          onClick={() => {
                            const next = !bounds;
                            setBoundsState((prev) => ({ ...prev, [d.serial]: next }));
                            void handleQuickControl(d.serial, { kind: "layoutBounds", enabled: next });
                          }}
                        />
                        <button
                          type="button"
                          className={styles.keyBtn}
                          disabled={busy !== null}
                          onClick={() => void handleQuickControl(d.serial, { kind: "keyEvent", keycode: 4 })}
                        >
                          <T>Back</T>
                        </button>
                        <button
                          type="button"
                          className={styles.keyBtn}
                          disabled={busy !== null}
                          onClick={() => void handleQuickControl(d.serial, { kind: "keyEvent", keycode: 3 })}
                        >
                          <T>Home</T>
                        </button>
                        <button
                          type="button"
                          className={styles.keyBtn}
                          disabled={busy !== null}
                          onClick={() => void handleQuickControl(d.serial, { kind: "keyEvent", keycode: 187 })}
                        >
                          <T>Recents</T>
                        </button>
                        <button
                          type="button"
                          className={styles.keyBtn}
                          disabled={busy !== null}
                          onClick={() => void handleQuickControl(d.serial, { kind: "keyEvent", keycode: 26 })}
                        >
                          <T>Power</T>
                        </button>
                      </div>
                    )}
                  </div>
                );
              })
            )
          ) : avds.length === 0 ? (
            <EmptyState title="No Android Virtual Devices">
              <span>
                <T>Create an AVD using the + button above or Android Studio's Device Manager.</T>
              </span>
            </EmptyState>
          ) : (
            avds.map((avd) => {
              const runningSerial = runningAvdSerial(avd.name);
              const isActive = selected?.kind === "avd" && selected.id === avd.name;
              const metaParts = [avd.apiLevel, avd.abi, avd.deviceName].filter(Boolean);
              return (
                <div key={avd.name} className={clsx(styles.card, isActive && styles.cardActive)}>
                  <div className={styles.cardHeader}>
                    <div className={styles.titleGroup}>
                      <div className={styles.titleRow}>
                        <span className={styles.name}>{avd.displayName}</span>
                        {runningSerial && (
                          <span className={clsx(styles.badge, styles.badgeOnline)}>
                            <T>Running</T>
                          </span>
                        )}
                      </div>
                      <span className={styles.meta}>{metaParts.join(" · ") || avd.name}</span>
                    </div>
                    <div className={styles.actions}>
                      {runningSerial ? (
                        <IconButton
                          icon="stop"
                          title="Stop Emulator"
                          size="small"
                          disabled={busy !== null}
                          onClick={() =>
                            void runAction(`stop:${avd.name}`, async () => {
                              await call(commands.androidEmulatorStop(runningSerial));
                              handleRefresh();
                            })
                          }
                        />
                      ) : (
                        <>
                          <IconButton
                            icon="play"
                            title="Start Emulator"
                            size="small"
                            disabled={busy !== null}
                            onClick={() =>
                              void runAction(`start:${avd.name}`, async () => {
                                await call(commands.androidAvdLaunch(avd.name, false));
                                handleRefresh();
                              })
                            }
                          />
                          <IconButton
                            icon="restart"
                            title="Cold Boot Emulator"
                            size="small"
                            disabled={busy !== null}
                            onClick={() =>
                              void runAction(`cold:${avd.name}`, async () => {
                                await call(commands.androidAvdLaunch(avd.name, true));
                                handleRefresh();
                              })
                            }
                          />
                          <button
                            type="button"
                            className={styles.keyBtn}
                            disabled={busy !== null}
                            onClick={() =>
                              void (async () => {
                                const name = avd.displayName;
                                const ok = await confirm({
                                  title: "Wipe AVD Data",
                                  message: tx`Wipe all user data and snapshots for "${name}"?`,
                                  ok: "Wipe Data",
                                });
                                if (!ok) return;
                                await runAction(`wipe:${avd.name}`, async () => {
                                  await call(commands.androidAvdWipe(avd.name));
                                  notifications().notify({
                                    group: "android",
                                    level: "info",
                                    title: "AVD data wiped",
                                    body: name,
                                  });
                                });
                              })()
                            }
                          >
                            <T>Wipe</T>
                          </button>
                          <IconButton
                            icon="copy"
                            title="Duplicate AVD"
                            size="small"
                            disabled={busy !== null}
                            onClick={() => void handleCloneAvd(avd.name)}
                          />
                          <IconButton
                            icon="edit"
                            title="Edit config.ini"
                            size="small"
                            disabled={busy !== null}
                            onClick={() => void handleEditAvdConfig(avd.name)}
                          />
                          <IconButton
                            icon="trash"
                            title="Delete AVD"
                            size="small"
                            disabled={busy !== null}
                            onClick={() =>
                              void (async () => {
                                const name = avd.displayName;
                                const ok = await confirm({
                                  title: "Delete AVD",
                                  message: tx`Delete virtual device "${name}" permanently?`,
                                  ok: "Delete",
                                });
                                if (!ok) return;
                                await runAction(`del:${avd.name}`, async () => {
                                  await call(commands.androidAvdDelete(avd.name));
                                  handleRefresh();
                                });
                              })()
                            }
                          />
                        </>
                      )}
                    </div>
                  </div>
                </div>
              );
            })
          )}
        </div>
      )}

      <Dialog
        open={pairOpen}
        title="Pair Android Device Over Wi-Fi"
        onClose={() => setPairOpen(false)}
        width={420}
        buttons={[
          {
            label: "Pair",
            role: "default",
            disabled: busy !== null || !pairHostPort.trim() || !pairCode.trim(),
            onClick: () => void handlePairSubmit(),
          },
          { label: "Cancel", role: "cancel" },
        ]}
      >
        <div className={styles.form}>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>IP address and pairing port:</T>
            </span>
            <Input
              placeholder="192.168.1.10:37123"
              value={pairHostPort}
              onChange={(e) => setPairHostPort(e.target.value)}
            />
          </div>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>Wi-Fi pairing code:</T>
            </span>
            <Input placeholder="123456" value={pairCode} onChange={(e) => setPairCode(e.target.value)} />
          </div>
          <span className={styles.hint}>
            <T>On your device, open Developer Options &gt; Wireless debugging &gt; Pair device with pairing code.</T>
          </span>
          {mdnsServices.length > 0 && (
            <div className={styles.field}>
              <span className={styles.fieldLabel}>
                <T>Discovered wireless ADB services (mDNS):</T>
              </span>
              {mdnsServices.map((svc) => (
                <div key={`${svc.name}:${svc.address}`} className={styles.titleRow}>
                  <span className={styles.meta}>
                    {svc.address} ({svc.serviceType})
                  </span>
                  <button type="button" className={styles.keyBtn} onClick={() => setPairHostPort(svc.address)}>
                    <T>Use</T>
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>
      </Dialog>

      <Dialog
        open={createOpen}
        title="Create Android Virtual Device"
        onClose={() => setCreateOpen(false)}
        width={460}
        buttons={[
          {
            label: "Create",
            role: "default",
            disabled: busy !== null || !avdName.trim() || !avdImage,
            onClick: () => void handleCreateAvd(),
          },
          { label: "Cancel", role: "cancel" },
        ]}
      >
        <div className={styles.form}>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>AVD name:</T>
            </span>
            <Input placeholder="Pixel_9_API_36" value={avdName} onChange={(e) => setAvdName(e.target.value)} />
          </div>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>System image:</T>
            </span>
            <Select
              aria-label="System image"
              placeholder="No installed system images found"
              value={avdImage}
              options={images.map((img) => ({
                value: img.id,
                verbatim: true,
                label: `${img.apiLevel} · ${img.tag} (${img.abi})`,
              }))}
              onChange={(val) => setAvdImage(val)}
            />
          </div>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>
              <T>Hardware profile (optional):</T>
            </span>
            <Input placeholder="pixel_8" value={avdProfile} onChange={(e) => setAvdProfile(e.target.value)} />
          </div>
        </div>
      </Dialog>
    </div>
  );
}
