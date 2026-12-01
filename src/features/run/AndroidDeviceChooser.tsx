/**
 * Title bar device picker for Android Gradle projects: connected devices (`adb devices`) and
 * configured AVDs (`~/.android/avd`), with Launch / Cold Boot / Stop Emulator actions.
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { BarButton, Icon, Menu, type MenuItem } from "@/ui";
import { executeAction } from "@/platform/actions";
import { useBuildModel } from "@/platform/buildModel";
import { useTx } from "@/platform/i18n";
import type { AndroidAvd, AndroidDevice } from "@/platform/ipc";
import { useProject } from "@/platform/project";
import {
  avdTargetId,
  currentAndroidTarget,
  deviceLabel,
  isEmulatorSerial,
  launchAndroidAvd,
  refreshAndroidDevices,
  selectAndroidTarget,
  stopAndroidEmulator,
  useAndroidDevices,
  watchAndroidDevices,
} from "@/workbench/androidDevices";
import { androidModulesOf } from "@/workbench/androidVariants";
import styles from "./Run.module.css";

export function AndroidDeviceChooser() {
  const root = useProject((s) => s.project?.root);
  const model = useBuildModel((s) => s.model);
  const hasAndroid = useMemo(() => androidModulesOf(model).length > 0, [model]);
  return hasAndroid && root ? <Chooser root={root} /> : null;
}

function Chooser({ root }: { root: string }) {
  const tx = useTx();
  const anchor = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const state = useAndroidDevices();
  useEffect(() => watchAndroidDevices(root), [root]);

  const { devices, avds, error, busy, loaded } = state;
  const current = currentAndroidTarget(state);
  const label = current?.label ?? (error ? tx("Android devices unavailable") : tx("No Android devices"));

  const deviceRow = (d: AndroidDevice): MenuItem => {
    const online = d.state === "device";
    const rowLabel = online ? deviceLabel(d) : `${deviceLabel(d)} (${d.state})`;
    const isEmu = isEmulatorSerial(d.serial);
    return {
      id: d.serial,
      label: rowLabel,
      verbatim: true,
      checked: current?.id === d.serial,
      hint: d.serial,
      performOnSelect: true,
      run: () => selectAndroidTarget(d.serial),
      ...(isEmu
        ? {
            submenu: [
              {
                label: tx("Stop Emulator"),
                disabled: !!busy,
                run: () => void stopAndroidEmulator(d),
              },
            ],
          }
        : {}),
    };
  };

  const avdRow = (a: AndroidAvd): MenuItem => {
    const id = avdTargetId(a.name);
    const meta = [a.apiLevel, a.abi].filter(Boolean).join(" · ");
    return {
      id,
      label: meta ? `${a.displayName} · ${meta}` : a.displayName,
      verbatim: true,
      checked: current?.id === id,
      performOnSelect: true,
      run: () => selectAndroidTarget(id),
      submenu: [
        { label: tx("Launch"), disabled: !!busy, run: () => void launchAndroidAvd(a, false) },
        { label: tx("Cold Boot"), disabled: !!busy, run: () => void launchAndroidAvd(a, true) },
      ],
    };
  };

  const items: MenuItem[] = [
    ...(devices.length ? [{ kind: "header", label: tx("Running Devices") } as const, ...devices.map(deviceRow)] : []),
    ...(avds.length ? [{ kind: "header", label: tx("Available AVDs") } as const, ...avds.map(avdRow)] : []),
    ...(error ? [{ label: error, verbatim: true, disabled: true }] : []),
    ...(loaded && !error && !devices.length && !avds.length
      ? [{ label: tx("No devices or AVDs found"), disabled: true }]
      : []),
    { kind: "separator" },
    { label: tx("Refresh Devices"), run: () => void refreshAndroidDevices() },
    { label: tx("Open Logcat"), run: () => void executeAction("toolwindow.logcat") },
  ];

  return (
    <>
      <BarButton
        ref={anchor}
        variant="title"
        className={styles.widgetDevice}
        data-toolbar-icon-dropdown=""
        tooltip={tx("Android Device")}
        aria-label={tx`Android Device: ${label}`}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => {
          if (!open) void refreshAndroidDevices();
          setOpen(!open);
        }}
      >
        <Icon name={error ? "warning" : "android-device"} size={16} />
        <span className={styles.widgetName} data-toolbar-label="">
          {busy && busy === current?.id ? `${label}…` : label}
        </span>
        <Icon name="chevron-down" size={14} className={styles.widgetChevron} />
      </BarButton>
      <Menu open={open} anchor={anchor} items={items} placement="bottom-end" onClose={() => setOpen(false)} />
    </>
  );
}
