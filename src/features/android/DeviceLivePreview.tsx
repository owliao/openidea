/**
 * Interactive live screen preview for connected Android devices & emulators inside Device Manager
 * (Android Studio "Running Devices"-style mirror): streams downsampled frames over Tauri Channel,
 * maps click / long-press / drag-swipe / wheel-scroll / keyboard events back to exact device pixels,
 * and provides hardware buttons (Power, Volume, Rotate, Back, Home, Recents, Screenshot, Record).
 */
import { useEffect, useRef, useState } from "react";
import clsx from "clsx";
import { Channel } from "@tauri-apps/api/core";
import {
  call,
  commands,
  isCancelled,
  isTauri,
  nextRequestId,
  type AndroidDevice,
  type AndroidQuickControl,
  type AndroidScreenFrame,
} from "@/platform/ipc";
import { Button, EmptyState, IconButton, T } from "@/ui";
import { deviceLabel } from "@/workbench/androidDevices";
import { editorService, notifications } from "@/workbench/contributions";
import styles from "./DeviceLivePreview.module.css";

const MAX_PREVIEW_DIM = 960;
const TAP_SLOP_PX = 10;
const LONG_PRESS_MS = 400;
const WHEEL_THROTTLE_MS = 220;

export interface DevicePoint {
  x: number;
  y: number;
}

export type PointerGesture =
  | { kind: "tap"; x: number; y: number }
  | { kind: "swipe"; x1: number; y1: number; x2: number; y2: number; durationMs: number };

export type MappedKeyAction = { kind: "key"; keycode: number } | { kind: "text"; text: string } | null;

/** Maps a viewport client coordinate `(clientX, clientY)` inside `rect` to native device pixels. */
export function mapClientPointToDevice(
  clientX: number,
  clientY: number,
  rect: { left: number; top: number; width: number; height: number },
  deviceWidth: number,
  deviceHeight: number,
): DevicePoint | null {
  if (rect.width <= 0 || rect.height <= 0 || deviceWidth <= 0 || deviceHeight <= 0) return null;
  const rx = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
  const ry = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));
  return {
    x: Math.round(rx * deviceWidth),
    y: Math.round(ry * deviceHeight),
  };
}

/** Classifies a pointer-down -> pointer-up interaction as tap, long-press, or swipe. */
export function classifyPointerGesture(
  startClient: DevicePoint,
  endClient: DevicePoint,
  startDevice: DevicePoint,
  endDevice: DevicePoint,
  elapsedMs: number,
): PointerGesture {
  const dist = Math.hypot(endClient.x - startClient.x, endClient.y - startClient.y);
  if (dist < TAP_SLOP_PX) {
    if (elapsedMs >= LONG_PRESS_MS) {
      return {
        kind: "swipe",
        x1: startDevice.x,
        y1: startDevice.y,
        x2: startDevice.x,
        y2: startDevice.y,
        durationMs: Math.min(Math.max(elapsedMs, 500), 2000),
      };
    }
    return { kind: "tap", x: startDevice.x, y: startDevice.y };
  }
  return {
    kind: "swipe",
    x1: startDevice.x,
    y1: startDevice.y,
    x2: endDevice.x,
    y2: endDevice.y,
    durationMs: Math.min(Math.max(elapsedMs, 80), 1500),
  };
}

/** Maps a DOM KeyboardEvent key into an Android keycode or printable text input. */
export function mapKeyboardKeyToAndroid(key: string, ctrlOrMeta: boolean): MappedKeyAction {
  if (ctrlOrMeta) return null;
  switch (key) {
    case "Backspace":
      return { kind: "key", keycode: 67 };
    case "Enter":
      return { kind: "key", keycode: 66 };
    case "Escape":
      return { kind: "key", keycode: 4 };
    case "Tab":
      return { kind: "key", keycode: 61 };
    case "ArrowUp":
      return { kind: "key", keycode: 19 };
    case "ArrowDown":
      return { kind: "key", keycode: 20 };
    case "ArrowLeft":
      return { kind: "key", keycode: 21 };
    case "ArrowRight":
      return { kind: "key", keycode: 22 };
    default:
      if (key.length === 1 && key.charCodeAt(0) >= 32 && key.charCodeAt(0) <= 126) {
        return { kind: "text", text: key };
      }
      return null;
  }
}

interface DeviceLivePreviewProps {
  devices: readonly AndroidDevice[];
  serial: string | null;
  onSelectSerial: (serial: string) => void;
  recording: boolean;
  onToggleRecord: (serial: string) => void;
}

interface PointerStartState {
  client: DevicePoint;
  device: DevicePoint;
  at: number;
}

interface TapRipple {
  id: number;
  leftPct: number;
  topPct: number;
}

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

export function DeviceLivePreview({
  devices,
  serial,
  onSelectSerial,
  recording,
  onToggleRecord,
}: DeviceLivePreviewProps) {
  const onlineDevices = devices.filter((d) => d.state === "device");
  const activeSerial =
    (serial && onlineDevices.some((d) => d.serial === serial) ? serial : onlineDevices[0]?.serial) ?? null;

  const [paused, setPaused] = useState(false);
  const [streamEpoch, setStreamEpoch] = useState(0);
  const [frameState, setFrameState] = useState<{ serial: string; frame: AndroidScreenFrame } | null>(null);
  const [errorState, setErrorState] = useState<{ serial: string; message: string } | null>(null);
  const [rotation, setRotation] = useState(0);
  const [zoomPct, setZoomPct] = useState<number | null>(null);
  const [ripple, setRipple] = useState<TapRipple | null>(null);

  const imgRef = useRef<HTMLImageElement>(null);
  const dragRef = useRef<PointerStartState | null>(null);
  const wheelAtRef = useRef(0);
  const textBufRef = useRef("");
  const textTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const rippleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const frame = frameState && frameState.serial === activeSerial ? frameState.frame : null;
  const streamError = errorState && errorState.serial === activeSerial ? errorState.message : null;

  // Stream frames over Tauri Channel while Preview tab is active and not paused.
  useEffect(() => {
    if (!activeSerial || paused || !isTauri()) return;
    const targetSerial = activeSerial;
    const request = nextRequestId();
    let active = true;

    const channel = new Channel<AndroidScreenFrame>((incoming) => {
      if (!active) return;
      setErrorState((prev) => (prev?.serial === targetSerial ? null : prev));
      setFrameState({ serial: targetSerial, frame: incoming });
    });

    call(commands.androidScreenMirror(request, targetSerial, MAX_PREVIEW_DIM, channel)).catch((e) => {
      if (!active || isCancelled(e)) return;
      setErrorState({ serial: targetSerial, message: errorText(e) });
    });

    return () => {
      active = false;
      void commands.cancelRequest(request);
    };
  }, [activeSerial, paused, streamEpoch]);

  // Track live zoom percentage relative to native device width.
  useEffect(() => {
    const img = imgRef.current;
    if (!img || !frame) return;
    const measure = () => {
      const rect = img.getBoundingClientRect();
      if (rect.width > 0 && frame.deviceWidth > 0) {
        setZoomPct(Math.round((rect.width / frame.deviceWidth) * 100));
      }
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(img);
    return () => ro.disconnect();
  }, [frame]);

  useEffect(
    () => () => {
      if (textTimerRef.current) clearTimeout(textTimerRef.current);
      if (rippleTimerRef.current) clearTimeout(rippleTimerRef.current);
    },
    [],
  );

  const sendControl = (control: AndroidQuickControl) => {
    if (!activeSerial) return;
    void call(commands.androidDeviceQuickControl(activeSerial, control)).catch((e) => {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Device control failed",
        body: errorText(e),
      });
    });
  };

  const handleRotate = (delta: number) => {
    const next = (rotation + delta + 4) % 4;
    setRotation(next);
    sendControl({ kind: "rotate", rotation: next });
  };

  const handleScreenshot = () => {
    if (!activeSerial) return;
    void call(commands.androidScreencap(activeSerial))
      .then((savedPath) => {
        notifications().notify({
          group: "android",
          level: "info",
          title: "Screenshot saved",
          body: savedPath,
        });
        return editorService().openFile(savedPath, { focus: true });
      })
      .catch((e) => {
        notifications().notify({
          group: "android",
          level: "error",
          title: "Screenshot failed",
          body: errorText(e),
        });
      });
  };

  const showRipple = (leftPct: number, topPct: number) => {
    setRipple({ id: Date.now(), leftPct, topPct });
    if (rippleTimerRef.current) clearTimeout(rippleTimerRef.current);
    rippleTimerRef.current = setTimeout(() => setRipple(null), 260);
  };

  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || !activeSerial || !frame || !imgRef.current) return;
    const rect = imgRef.current.getBoundingClientRect();
    const pt = mapClientPointToDevice(e.clientX, e.clientY, rect, frame.deviceWidth, frame.deviceHeight);
    if (!pt) return;
    e.currentTarget.setPointerCapture?.(e.pointerId);
    dragRef.current = { client: { x: e.clientX, y: e.clientY }, device: pt, at: Date.now() };
  };

  const handlePointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    const start = dragRef.current;
    dragRef.current = null;
    if (!start || !activeSerial || !frame || !imgRef.current) return;
    const rect = imgRef.current.getBoundingClientRect();
    const endPt =
      mapClientPointToDevice(e.clientX, e.clientY, rect, frame.deviceWidth, frame.deviceHeight) ?? start.device;
    const gesture = classifyPointerGesture(
      start.client,
      { x: e.clientX, y: e.clientY },
      start.device,
      endPt,
      Date.now() - start.at,
    );
    if (gesture.kind === "tap") {
      showRipple((endPt.x / frame.deviceWidth) * 100, (endPt.y / frame.deviceHeight) * 100);
      void call(commands.androidUiTap(activeSerial, gesture.x, gesture.y)).catch(() => {});
    } else {
      void call(
        commands.androidUiSwipe(activeSerial, gesture.x1, gesture.y1, gesture.x2, gesture.y2, gesture.durationMs),
      ).catch(() => {});
    }
  };

  const handleWheel = (e: React.WheelEvent<HTMLDivElement>) => {
    if (!activeSerial || !frame || !imgRef.current) return;
    const now = Date.now();
    if (now - wheelAtRef.current < WHEEL_THROTTLE_MS) return;
    wheelAtRef.current = now;
    const rect = imgRef.current.getBoundingClientRect();
    const pt = mapClientPointToDevice(e.clientX, e.clientY, rect, frame.deviceWidth, frame.deviceHeight);
    if (!pt) return;
    const delta = Math.round(frame.deviceHeight * 0.22);
    const dy = e.deltaY > 0 ? -delta : delta;
    const y2 = Math.max(0, Math.min(frame.deviceHeight, pt.y + dy));
    void call(commands.androidUiSwipe(activeSerial, pt.x, pt.y, pt.x, y2, 180)).catch(() => {});
  };

  const flushText = (targetSerial: string) => {
    const text = textBufRef.current;
    textBufRef.current = "";
    if (!text) return;
    void call(commands.androidUiInputText(targetSerial, text)).catch(() => {});
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (!activeSerial) return;
    const mapped = mapKeyboardKeyToAndroid(e.key, e.ctrlKey || e.metaKey || e.altKey);
    if (!mapped) return;
    e.preventDefault();
    if (mapped.kind === "key") {
      flushText(activeSerial);
      sendControl({ kind: "keyEvent", keycode: mapped.keycode });
    } else {
      textBufRef.current += mapped.text;
      if (textTimerRef.current) clearTimeout(textTimerRef.current);
      const targetSerial = activeSerial;
      textTimerRef.current = setTimeout(() => flushText(targetSerial), 120);
    }
  };

  if (onlineDevices.length === 0) {
    return (
      <EmptyState title="No online Android device to preview">
        <span>
          <T>Start an emulator from the Virtual tab or connect a device over USB/Wi-Fi to view its live screen.</T>
        </span>
      </EmptyState>
    );
  }

  return (
    <div className={styles.root}>
      <div className={styles.deviceTabs} role="tablist" aria-label="Preview devices">
        {onlineDevices.map((d) => {
          const isCurrent = d.serial === activeSerial;
          return (
            <button
              key={d.serial}
              type="button"
              role="tab"
              aria-selected={isCurrent}
              className={clsx(styles.deviceTab, isCurrent && styles.deviceTabActive)}
              onClick={() => onSelectSerial(d.serial)}
            >
              <span className={clsx(styles.liveDot, paused && isCurrent && styles.liveDotPaused)} />
              <span>{deviceLabel(d)}</span>
            </button>
          );
        })}
      </div>

      <div className={styles.controls}>
        <button
          type="button"
          className={styles.ctrlBtn}
          title="Power"
          onClick={() => sendControl({ kind: "keyEvent", keycode: 26 })}
        >
          <T>Power</T>
        </button>
        <button
          type="button"
          className={styles.ctrlBtn}
          title="Volume Up"
          onClick={() => sendControl({ kind: "keyEvent", keycode: 24 })}
        >
          Vol+
        </button>
        <button
          type="button"
          className={styles.ctrlBtn}
          title="Volume Down"
          onClick={() => sendControl({ kind: "keyEvent", keycode: 25 })}
        >
          Vol-
        </button>
        <span className={styles.sep} />
        <IconButton icon="undo" size="small" title="Rotate Left" onClick={() => handleRotate(-1)} />
        <IconButton icon="redo" size="small" title="Rotate Right" onClick={() => handleRotate(1)} />
        <span className={styles.sep} />
        <button type="button" className={styles.ctrlBtn} onClick={() => sendControl({ kind: "keyEvent", keycode: 4 })}>
          <T>Back</T>
        </button>
        <button type="button" className={styles.ctrlBtn} onClick={() => sendControl({ kind: "keyEvent", keycode: 3 })}>
          <T>Home</T>
        </button>
        <button
          type="button"
          className={styles.ctrlBtn}
          onClick={() => sendControl({ kind: "keyEvent", keycode: 187 })}
        >
          <T>Recents</T>
        </button>
        <span className={styles.sep} />
        <IconButton icon="image" size="small" title="Take Screenshot" onClick={handleScreenshot} />
        <button
          type="button"
          className={clsx(styles.ctrlBtn, recording && styles.ctrlBtnActive)}
          onClick={() => activeSerial && onToggleRecord(activeSerial)}
        >
          {recording ? <T>Stop Rec</T> : <T>Record</T>}
        </button>
        <IconButton
          icon={paused ? "play" : "pause"}
          size="small"
          title={paused ? "Resume Live Preview" : "Pause Live Preview"}
          onClick={() => setPaused((p) => !p)}
        />
      </div>

      <div
        className={styles.stage}
        tabIndex={0}
        aria-label="Live Android device screen"
        onKeyDown={handleKeyDown}
        onWheel={handleWheel}
      >
        {streamError ? (
          <div className={styles.errorBox}>
            <span>{streamError}</span>
            <Button
              size="small"
              onClick={() => {
                setErrorState(null);
                setStreamEpoch((n) => n + 1);
              }}
            >
              <T>Retry</T>
            </Button>
          </div>
        ) : frame ? (
          <div className={styles.screenWrap} onPointerDown={handlePointerDown} onPointerUp={handlePointerUp}>
            <img
              ref={imgRef}
              className={styles.screenImg}
              src={`data:image/png;base64,${frame.pngBase64}`}
              alt="Android live device screen"
              draggable={false}
            />
            {ripple && (
              <span
                key={ripple.id}
                className={styles.ripple}
                style={{ left: `${ripple.leftPct}%`, top: `${ripple.topPct}%` }}
              />
            )}
          </div>
        ) : (
          <EmptyState title={paused ? "Live preview paused" : "Connecting to device screen…"}>
            <span>
              <T>Click, drag, scroll, or focus and type to control the device directly.</T>
            </span>
          </EmptyState>
        )}
        {zoomPct !== null && frame && <span className={styles.zoomBadge}>{zoomPct}%</span>}
      </div>

      <div className={styles.statusBar}>
        <span>{frame ? `${frame.deviceWidth} × ${frame.deviceHeight}` : activeSerial}</span>
        <span>{paused ? <T>Paused</T> : <T>Live · click, drag or type</T>}</span>
      </div>
    </div>
  );
}
