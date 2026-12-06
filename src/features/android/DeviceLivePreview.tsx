/**
 * Interactive live screen preview for connected Android devices & emulators inside Device Manager
 * (Android Studio "Running Devices"-style mirror): decodes hardware-encoded H.264 streams via
 * WebCodecs `VideoDecoder` directly onto a `<canvas>` with zero per-frame React re-renders (and
 * seamlessly falls back to off-main-thread `createImageBitmap` PNG decoding when needed), streams
 * real-time touch down/move/up, 2-finger pinch-to-zoom (Alt+drag or trackpad pinch), native
 * mouse-wheel scroll, clipboard paste, right-click Back, and keyboard/shortcut input through a
 * persistent sub-millisecond Android InputAgent (with automatic `adb shell input` fallback).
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
  type AndroidLiveInput,
  type AndroidQuickControl,
  type AndroidScreenFrame,
} from "@/platform/ipc";
import { Button, EmptyState, IconButton, T } from "@/ui";
import { deviceLabel } from "@/workbench/androidDevices";
import { editorService, notifications } from "@/workbench/contributions";
import styles from "./DeviceLivePreview.module.css";

const QUALITY_PRESETS = [640, 960, 1280] as const;
type QualityDim = (typeof QUALITY_PRESETS)[number];

const TAP_SLOP_PX = 10;
const LONG_PRESS_MS = 400;
const WHEEL_FALLBACK_THROTTLE_MS = 200;
const TRACKPAD_PINCH_IDLE_MS = 160;
const STAGE_PADDING_PX = 20;

const META_SHIFT_ON = 0x0001;
const META_CTRL_ON = 0x1000;

export interface DevicePoint {
  x: number;
  y: number;
}

export interface PinchPair {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

export interface FittedViewport {
  width: number;
  height: number;
  zoomPct: number;
}

export type PointerGesture =
  | { kind: "tap"; x: number; y: number }
  | { kind: "swipe"; x1: number; y1: number; x2: number; y2: number; durationMs: number };

export type MappedKeyAction =
  | { kind: "key"; keycode: number; metaState?: number }
  | { kind: "text"; text: string }
  | null;

export interface LiveInputQueueItem {
  event: AndroidLiveInput;
  onResult?: (delivered: boolean) => void;
}

export interface LiveInputQueue {
  enqueue: (event: AndroidLiveInput, onResult?: (delivered: boolean) => void) => void;
  clear: () => void;
}

/**
 * Strict-FIFO coalescing queue for real-time touch/pinch/scroll/key events:
 * - Only one IPC call is in flight at a time so `touchUp`/`pinchUp` can never overtake a move.
 * - Queued `touchMove` and `pinchMove` collapse to the latest position; queued `scroll` deltas
 *   accumulate smoothly.
 * - `touchDown`, `touchUp`, `touchCancel`, `pinchDown`, `pinchUp`, `pinchCancel`, `keyEvent`,
 *   and `text` are never dropped.
 */
export function createLiveInputQueue(send: (event: AndroidLiveInput) => Promise<boolean>): LiveInputQueue {
  const queue: LiveInputQueueItem[] = [];
  let draining = false;
  let clearedGen = 0;

  const drain = () => {
    if (draining) return;
    const item = queue.shift();
    if (!item) return;
    draining = true;
    const gen = clearedGen;
    send(item.event)
      .catch(() => false)
      .then((delivered) => {
        if (gen === clearedGen) {
          item.onResult?.(delivered);
        }
      })
      .finally(() => {
        draining = false;
        if (queue.length > 0 && gen === clearedGen) {
          drain();
        }
      });
  };

  return {
    enqueue(event, onResult) {
      const tail = queue[queue.length - 1];
      if (event.kind === "touchMove" && tail?.event.kind === "touchMove") {
        queue[queue.length - 1] = { event, onResult };
      } else if (event.kind === "pinchMove" && tail?.event.kind === "pinchMove") {
        queue[queue.length - 1] = { event, onResult };
      } else if (event.kind === "scroll" && tail?.event.kind === "scroll") {
        queue[queue.length - 1] = {
          event: {
            kind: "scroll",
            x: event.x,
            y: event.y,
            vscroll: Math.max(-12, Math.min(12, (tail.event.vscroll ?? 0) + (event.vscroll ?? 0))),
            hscroll: Math.max(-12, Math.min(12, (tail.event.hscroll ?? 0) + (event.hscroll ?? 0))),
          },
          onResult: onResult ?? tail.onResult,
        };
      } else {
        queue.push({ event, onResult });
      }
      drain();
    },
    clear() {
      clearedGen += 1;
      queue.length = 0;
    },
  };
}

/** Computes symmetric 2-finger pinch coordinates mirrored across the device screen center. */
export function computeSymmetricPinch(cursor: DevicePoint, deviceW: number, deviceH: number): PinchPair {
  const clampX = (v: number) => Math.max(0, Math.min(deviceW, Math.round(v)));
  const clampY = (v: number) => Math.max(0, Math.min(deviceH, Math.round(v)));
  return {
    x1: clampX(cursor.x),
    y1: clampY(cursor.y),
    x2: clampX(deviceW - cursor.x),
    y2: clampY(deviceH - cursor.y),
  };
}

/** Converts DOM WheelEvent deltas into Android `AXIS_VSCROLL` / `AXIS_HSCROLL` units. */
export function wheelEventToAndroidScroll(
  deltaX: number,
  deltaY: number,
  deltaMode: number,
): { vscroll: number; hscroll: number } {
  const mult = deltaMode === 1 ? 32 : deltaMode === 2 ? 320 : 1;
  const pxY = deltaY * mult;
  const pxX = deltaX * mult;
  // Android AXIS_VSCROLL is positive when scrolling up (opposite of DOM deltaY).
  const vscroll = Math.max(-12, Math.min(12, -(pxY / 40)));
  const hscroll = Math.max(-12, Math.min(12, pxX / 40));
  return { vscroll, hscroll };
}

/** Decodes a standard base64 string into a `Uint8Array` (Safari 15.4+ compatible). */
export function decodeBase64ToBytes(b64: string): Uint8Array<ArrayBuffer> {
  const bin = atob(b64);
  const len = bin.length;
  const out = new Uint8Array(new ArrayBuffer(len));
  for (let i = 0; i < len; i += 1) {
    out[i] = bin.charCodeAt(i);
  }
  return out;
}

/**
 * Computes the largest exact-aspect-ratio CSS size inside `(stageW, stageH)` for a device screen
 * of `(deviceW, deviceH)` so the canvas fills available space with zero letterbox distortion.
 */
export function fitDisplaySize(
  stageW: number,
  stageH: number,
  deviceW: number,
  deviceH: number,
): FittedViewport | null {
  if (stageW <= 0 || stageH <= 0 || deviceW <= 0 || deviceH <= 0) return null;
  const scale = Math.min(stageW / deviceW, stageH / deviceH);
  const width = Math.max(1, Math.floor(deviceW * scale));
  const height = Math.max(1, Math.floor(deviceH * scale));
  return {
    width,
    height,
    zoomPct: Math.max(1, Math.round((width / deviceW) * 100)),
  };
}

/** Aligns native device dimensions with a decoded frame's portrait/landscape orientation. */
export function syncOrientationDimensions(
  deviceW: number,
  deviceH: number,
  frameW: number,
  frameH: number,
): { width: number; height: number } {
  if (deviceW <= 0 || deviceH <= 0 || frameW <= 0 || frameH <= 0) {
    return { width: deviceW, height: deviceH };
  }
  const deviceLandscape = deviceW > deviceH;
  const frameLandscape = frameW > frameH;
  if (deviceLandscape !== frameLandscape) {
    return { width: deviceH, height: deviceW };
  }
  return { width: deviceW, height: deviceH };
}

function supportsWebCodecsH264(): boolean {
  return typeof VideoDecoder === "function" && typeof EncodedVideoChunk === "function";
}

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

/** Classifies a pointer-down -> pointer-up interaction as tap, long-press, or swipe (fallback). */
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

/** Maps a DOM KeyboardEvent key into an Android keycode, modifier shortcut, or printable text. */
export function mapKeyboardKeyToAndroid(key: string, ctrlOrMeta: boolean, shiftKey = false): MappedKeyAction {
  if (ctrlOrMeta) {
    switch (key.toLowerCase()) {
      case "a":
        return { kind: "key", keycode: 29, metaState: META_CTRL_ON };
      case "c":
        return { kind: "key", keycode: 31, metaState: META_CTRL_ON };
      case "x":
        return { kind: "key", keycode: 52, metaState: META_CTRL_ON };
      case "z":
        return { kind: "key", keycode: 54, metaState: shiftKey ? META_CTRL_ON | META_SHIFT_ON : META_CTRL_ON };
      default:
        // Leave Cmd/Ctrl+V unhandled here so the native `onPaste` event delivers clipboard text.
        return null;
    }
  }
  switch (key) {
    case "Backspace":
      return { kind: "key", keycode: 67 };
    case "Delete":
      return { kind: "key", keycode: 112 };
    case "Enter":
      return { kind: "key", keycode: 66 };
    case "Escape":
      return { kind: "key", keycode: 4 };
    case "Tab":
      return { kind: "key", keycode: 61 };
    case "Home":
      return { kind: "key", keycode: 122 };
    case "End":
      return { kind: "key", keycode: 123 };
    case "PageUp":
      return { kind: "key", keycode: 92 };
    case "PageDown":
      return { kind: "key", keycode: 93 };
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

interface StreamMeta {
  serial: string;
  deviceWidth: number;
  deviceHeight: number;
  codec: "h264" | "png";
}

interface ActivePointerState {
  pointerId: number;
  mode: "touch" | "pinch";
  client: DevicePoint;
  device: DevicePoint;
  lastDevice: DevicePoint;
  lastPinch: PinchPair | null;
  at: number;
  /** `null` while touchDown is in-flight, `true` when InputAgent accepted, `false` for fallback. */
  liveAccepted: boolean | null;
}

interface TrackpadPinchSession {
  anchor: DevicePoint;
  radius: number;
  lastPair: PinchPair;
  timer: ReturnType<typeof setTimeout>;
}

interface TapRipple {
  id: number;
  leftPct: number;
  topPct: number;
}

interface PinchIndicator {
  p1LeftPct: number;
  p1TopPct: number;
  p2LeftPct: number;
  p2TopPct: number;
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
  const [qualityDim, setQualityDim] = useState<QualityDim>(960);
  const [streamEpoch, setStreamEpoch] = useState(0);
  const [metaState, setMetaState] = useState<StreamMeta | null>(null);
  const [errorState, setErrorState] = useState<{ serial: string; message: string } | null>(null);
  const [rotation, setRotation] = useState(0);
  const [viewport, setViewport] = useState<FittedViewport | null>(null);
  const [fps, setFps] = useState<number | null>(null);
  const [ripple, setRipple] = useState<TapRipple | null>(null);
  const [pinchDots, setPinchDots] = useState<PinchIndicator | null>(null);

  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const deviceDimsRef = useRef<{ width: number; height: number } | null>(null);
  const h264FallbackSerialsRef = useRef<Set<string>>(new Set());
  const paintedFramesRef = useRef(0);
  const dragRef = useRef<ActivePointerState | null>(null);
  const trackpadPinchRef = useRef<TrackpadPinchSession | null>(null);
  const wheelFallbackAtRef = useRef(0);
  const rippleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const inputQueueRef = useRef<{ serial: string; queue: LiveInputQueue } | null>(null);

  const meta = metaState && metaState.serial === activeSerial ? metaState : null;
  const streamError = errorState && errorState.serial === activeSerial ? errorState.message : null;

  // Maintain one strict-FIFO coalescing live input queue per active device serial.
  useEffect(() => {
    if (!activeSerial) {
      inputQueueRef.current?.queue.clear();
      inputQueueRef.current = null;
      return;
    }
    const targetSerial = activeSerial;
    const queue = createLiveInputQueue((event) =>
      call(commands.androidLiveInput(targetSerial, event)).catch(() => false),
    );
    inputQueueRef.current = { serial: targetSerial, queue };
    return () => {
      queue.clear();
      if (inputQueueRef.current?.queue === queue) {
        inputQueueRef.current = null;
      }
    };
  }, [activeSerial]);

  // Stream H.264 (WebCodecs) or fallback PNG frames directly onto `<canvas>` with zero React
  // re-renders per frame.
  useEffect(() => {
    if (!activeSerial || paused || !isTauri()) return;
    const targetSerial = activeSerial;
    const request = nextRequestId();
    const preferH264 = supportsWebCodecsH264() && !h264FallbackSerialsRef.current.has(targetSerial);

    let active = true;
    let decoder: VideoDecoder | null = null;
    let decoderConfigKey = "";
    let needKeyframe = true;
    let receivedH264Frame = false;
    let pendingVideoFrame: VideoFrame | null = null;
    let pendingBitmap: ImageBitmap | null = null;
    let rafId: number | null = null;
    let latestPngSeq = 0;

    paintedFramesRef.current = 0;

    const updateMeta = (deviceWidth: number, deviceHeight: number, codec: "h264" | "png") => {
      deviceDimsRef.current = { width: deviceWidth, height: deviceHeight };
      setMetaState((prev) => {
        if (
          prev &&
          prev.serial === targetSerial &&
          prev.deviceWidth === deviceWidth &&
          prev.deviceHeight === deviceHeight &&
          prev.codec === codec
        ) {
          return prev;
        }
        return { serial: targetSerial, deviceWidth, deviceHeight, codec };
      });
    };

    const schedulePaint = () => {
      if (rafId !== null) return;
      rafId = requestAnimationFrame(() => {
        rafId = null;
        const canvas = canvasRef.current;
        const ctx = canvas?.getContext("2d", { alpha: false }) ?? null;

        const vf = pendingVideoFrame;
        pendingVideoFrame = null;
        if (vf) {
          try {
            if (active && canvas && ctx) {
              const w = vf.displayWidth || vf.codedWidth;
              const h = vf.displayHeight || vf.codedHeight;
              if (w > 0 && h > 0) {
                if (canvas.width !== w || canvas.height !== h) {
                  canvas.width = w;
                  canvas.height = h;
                }
                ctx.drawImage(vf, 0, 0, w, h);
                paintedFramesRef.current += 1;
                const cur = deviceDimsRef.current;
                if (cur) {
                  const aligned = syncOrientationDimensions(cur.width, cur.height, w, h);
                  if (aligned.width !== cur.width || aligned.height !== cur.height) {
                    updateMeta(aligned.width, aligned.height, "h264");
                  }
                }
              }
            }
          } finally {
            vf.close();
          }
        }

        const bmp = pendingBitmap;
        pendingBitmap = null;
        if (bmp) {
          try {
            if (active && canvas && ctx && !vf) {
              if (canvas.width !== bmp.width || canvas.height !== bmp.height) {
                canvas.width = bmp.width;
                canvas.height = bmp.height;
              }
              ctx.drawImage(bmp, 0, 0);
              paintedFramesRef.current += 1;
            }
          } finally {
            bmp.close();
          }
        }
      });
    };

    const triggerH264Fallback = () => {
      if (!active || h264FallbackSerialsRef.current.has(targetSerial)) return;
      h264FallbackSerialsRef.current.add(targetSerial);
      active = false;
      void commands.cancelRequest(request);
      setStreamEpoch((n) => n + 1);
    };

    const ensureDecoder = (codec: string, configBase64: string): VideoDecoder | null => {
      const key = `${codec}:${configBase64}`;
      if (decoder && decoder.state !== "closed" && decoderConfigKey === key) {
        return decoder;
      }
      try {
        if (!decoder || decoder.state === "closed") {
          decoder = new VideoDecoder({
            output: (vf) => {
              if (!active) {
                vf.close();
                return;
              }
              receivedH264Frame = true;
              if (pendingVideoFrame) pendingVideoFrame.close();
              pendingVideoFrame = vf;
              schedulePaint();
            },
            error: () => {
              triggerH264Fallback();
            },
          });
        }
        decoder.configure({
          codec,
          description: decodeBase64ToBytes(configBase64),
          optimizeForLatency: true,
        });
        decoderConfigKey = key;
        return decoder;
      } catch {
        triggerH264Fallback();
        return null;
      }
    };

    const decodePngFrame = (incoming: AndroidScreenFrame) => {
      const mySeq = ++latestPngSeq;
      const bytes = decodeBase64ToBytes(incoming.dataBase64);
      const blob = new Blob([bytes], { type: "image/png" });

      const paintImageSource = (w: number, h: number, draw: (ctx: CanvasRenderingContext2D) => void) => {
        if (!active || mySeq < latestPngSeq || receivedH264Frame) return;
        const canvas = canvasRef.current;
        const ctx = canvas?.getContext("2d", { alpha: false });
        if (!canvas || !ctx || w <= 0 || h <= 0) return;
        if (canvas.width !== w || canvas.height !== h) {
          canvas.width = w;
          canvas.height = h;
        }
        draw(ctx);
        paintedFramesRef.current += 1;
      };

      if (typeof createImageBitmap === "function") {
        void createImageBitmap(blob)
          .then((bmp) => {
            if (!active || mySeq < latestPngSeq || receivedH264Frame) {
              bmp.close();
              return;
            }
            if (pendingBitmap) pendingBitmap.close();
            pendingBitmap = bmp;
            schedulePaint();
          })
          .catch(() => {});
      } else {
        const url = URL.createObjectURL(blob);
        const img = new Image();
        img.onload = () => {
          paintImageSource(img.naturalWidth, img.naturalHeight, (ctx) => ctx.drawImage(img, 0, 0));
          URL.revokeObjectURL(url);
        };
        img.onerror = () => URL.revokeObjectURL(url);
        img.src = url;
      }
    };

    const channel = new Channel<AndroidScreenFrame>((incoming) => {
      if (!active) return;
      setErrorState((prev) => (prev?.serial === targetSerial ? null : prev));

      if (incoming.codec === "h264Avcc") {
        if (!preferH264) return;
        if (incoming.isKeyframe) {
          if (!incoming.h264Codec || !incoming.h264ConfigBase64) return;
          const dec = ensureDecoder(incoming.h264Codec, incoming.h264ConfigBase64);
          if (!dec) return;
          needKeyframe = false;
          updateMeta(incoming.deviceWidth, incoming.deviceHeight, "h264");
        } else {
          if (needKeyframe || !decoder || decoder.state !== "configured") return;
          if (decoder.decodeQueueSize > 12) {
            needKeyframe = true;
            return;
          }
        }
        try {
          decoder?.decode(
            new EncodedVideoChunk({
              type: incoming.isKeyframe ? "key" : "delta",
              timestamp: incoming.timestampUs,
              data: decodeBase64ToBytes(incoming.dataBase64),
            }),
          );
        } catch {
          triggerH264Fallback();
        }
        return;
      }

      if (!receivedH264Frame) {
        updateMeta(incoming.deviceWidth, incoming.deviceHeight, "png");
        decodePngFrame(incoming);
      }
    });

    call(commands.androidScreenMirror(request, targetSerial, qualityDim, preferH264, channel)).catch((e) => {
      if (!active || isCancelled(e)) return;
      setErrorState({ serial: targetSerial, message: errorText(e) });
    });

    const fpsTimer = setInterval(() => {
      if (!active) return;
      const count = paintedFramesRef.current;
      paintedFramesRef.current = 0;
      setFps(count);
    }, 1000);

    return () => {
      active = false;
      clearInterval(fpsTimer);
      setFps(null);
      if (rafId !== null) cancelAnimationFrame(rafId);
      if (pendingVideoFrame) {
        pendingVideoFrame.close();
        pendingVideoFrame = null;
      }
      if (pendingBitmap) {
        pendingBitmap.close();
        pendingBitmap = null;
      }
      if (decoder && decoder.state !== "closed") {
        try {
          decoder.close();
        } catch {
          // Ignore decoder close errors on teardown.
        }
      }
      void commands.cancelRequest(request);
    };
  }, [activeSerial, paused, qualityDim, streamEpoch]);

  // One persistent ResizeObserver on `.stage` computes exact fitted `<canvas>` size and zoom %.
  const metaWidth = meta?.deviceWidth ?? 0;
  const metaHeight = meta?.deviceHeight ?? 0;
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage || metaWidth <= 0 || metaHeight <= 0) {
      setViewport(null);
      return;
    }
    const measure = () => {
      const availW = stage.clientWidth - STAGE_PADDING_PX;
      const availH = stage.clientHeight - STAGE_PADDING_PX;
      setViewport(fitDisplaySize(availW, availH, metaWidth, metaHeight));
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(stage);
    return () => ro.disconnect();
  }, [metaWidth, metaHeight]);

  useEffect(
    () => () => {
      if (rippleTimerRef.current) clearTimeout(rippleTimerRef.current);
      if (trackpadPinchRef.current) {
        clearTimeout(trackpadPinchRef.current.timer);
        trackpadPinchRef.current = null;
      }
    },
    [],
  );

  const enqueueLiveInput = (event: AndroidLiveInput, onResult?: (delivered: boolean) => void) => {
    const entry = inputQueueRef.current;
    if (!entry || entry.serial !== activeSerial) {
      onResult?.(false);
      return;
    }
    entry.queue.enqueue(event, onResult);
  };

  const sendKeyWithMeta = (keycode: number, metaState: number | null = null) => {
    if (!activeSerial) return;
    const targetSerial = activeSerial;
    enqueueLiveInput({ kind: "keyEvent", keycode, meta_state: metaState }, (delivered) => {
      if (delivered || metaState) return;
      void call(commands.androidDeviceQuickControl(targetSerial, { kind: "keyEvent", keycode })).catch((e) => {
        notifications().notify({
          group: "android",
          level: "error",
          title: "Device control failed",
          body: errorText(e),
        });
      });
    });
  };

  const sendControl = (control: AndroidQuickControl) => {
    if (!activeSerial) return;
    if (control.kind === "keyEvent") {
      sendKeyWithMeta(control.keycode, null);
      return;
    }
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

  const handleCycleQuality = () => {
    setQualityDim((cur) => {
      const idx = QUALITY_PRESETS.indexOf(cur);
      return QUALITY_PRESETS[(idx + 1) % QUALITY_PRESETS.length]!;
    });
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
    rippleTimerRef.current = setTimeout(() => setRipple(null), 220);
  };

  const showPinchIndicator = (pair: PinchPair, dims: { width: number; height: number }) => {
    setPinchDots({
      p1LeftPct: (pair.x1 / dims.width) * 100,
      p1TopPct: (pair.y1 / dims.height) * 100,
      p2LeftPct: (pair.x2 / dims.width) * 100,
      p2TopPct: (pair.y2 / dims.height) * 100,
    });
  };

  const sendFallbackGesture = (
    targetSerial: string,
    start: ActivePointerState,
    endClient: DevicePoint,
    endPt: DevicePoint,
  ) => {
    const gesture = classifyPointerGesture(start.client, endClient, start.device, endPt, Date.now() - start.at);
    if (gesture.kind === "tap") {
      void call(commands.androidUiTap(targetSerial, gesture.x, gesture.y)).catch(() => {});
    } else {
      void call(
        commands.androidUiSwipe(targetSerial, gesture.x1, gesture.y1, gesture.x2, gesture.y2, gesture.durationMs),
      ).catch(() => {});
    }
  };

  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    const dims = deviceDimsRef.current;
    if (!activeSerial || !dims || !canvasRef.current) return;
    // Right-click -> Android Back; Middle-click -> Android Home.
    if (e.button === 2) {
      e.preventDefault();
      sendKeyWithMeta(4);
      return;
    }
    if (e.button === 1) {
      e.preventDefault();
      sendKeyWithMeta(3);
      return;
    }
    if (e.button !== 0) return;

    const rect = canvasRef.current.getBoundingClientRect();
    const pt = mapClientPointToDevice(e.clientX, e.clientY, rect, dims.width, dims.height);
    if (!pt) return;
    e.currentTarget.setPointerCapture?.(e.pointerId);
    stageRef.current?.focus({ preventScroll: true });

    if (e.altKey) {
      const pair = computeSymmetricPinch(pt, dims.width, dims.height);
      const state: ActivePointerState = {
        pointerId: e.pointerId,
        mode: "pinch",
        client: { x: e.clientX, y: e.clientY },
        device: pt,
        lastDevice: pt,
        lastPinch: pair,
        at: Date.now(),
        liveAccepted: null,
      };
      dragRef.current = state;
      showPinchIndicator(pair, dims);
      enqueueLiveInput({ kind: "pinchDown", ...pair }, (delivered) => {
        state.liveAccepted = delivered;
      });
      return;
    }

    const state: ActivePointerState = {
      pointerId: e.pointerId,
      mode: "touch",
      client: { x: e.clientX, y: e.clientY },
      device: pt,
      lastDevice: pt,
      lastPinch: null,
      at: Date.now(),
      liveAccepted: null,
    };
    dragRef.current = state;
    showRipple((pt.x / dims.width) * 100, (pt.y / dims.height) * 100);

    enqueueLiveInput({ kind: "touchDown", x: pt.x, y: pt.y }, (delivered) => {
      state.liveAccepted = delivered;
    });
  };

  const handlePointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const state = dragRef.current;
    const dims = deviceDimsRef.current;
    if (!state || state.pointerId !== e.pointerId || state.liveAccepted === false || !dims || !canvasRef.current) {
      return;
    }
    const rect = canvasRef.current.getBoundingClientRect();
    const pt = mapClientPointToDevice(e.clientX, e.clientY, rect, dims.width, dims.height);
    if (!pt || (pt.x === state.lastDevice.x && pt.y === state.lastDevice.y)) return;
    state.lastDevice = pt;

    if (state.mode === "pinch") {
      const pair = computeSymmetricPinch(pt, dims.width, dims.height);
      state.lastPinch = pair;
      showPinchIndicator(pair, dims);
      enqueueLiveInput({ kind: "pinchMove", ...pair });
      return;
    }

    enqueueLiveInput({ kind: "touchMove", x: pt.x, y: pt.y });
  };

  const handlePointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    const state = dragRef.current;
    if (!state || state.pointerId !== e.pointerId) return;
    dragRef.current = null;
    setPinchDots(null);
    const dims = deviceDimsRef.current;
    if (!activeSerial || !dims || !canvasRef.current) return;

    const targetSerial = activeSerial;
    const rect = canvasRef.current.getBoundingClientRect();
    const endClient = { x: e.clientX, y: e.clientY };
    const endPt = mapClientPointToDevice(e.clientX, e.clientY, rect, dims.width, dims.height) ?? state.lastDevice;

    if (state.mode === "pinch") {
      const pair = computeSymmetricPinch(endPt, dims.width, dims.height);
      if (state.liveAccepted !== false) {
        enqueueLiveInput({ kind: "pinchUp", ...pair });
      }
      return;
    }

    if (state.liveAccepted === false) {
      sendFallbackGesture(targetSerial, state, endClient, endPt);
      return;
    }
    enqueueLiveInput({ kind: "touchUp", x: endPt.x, y: endPt.y }, (delivered) => {
      if (!delivered) {
        sendFallbackGesture(targetSerial, state, endClient, endPt);
      }
    });
  };

  const handlePointerCancel = (e: React.PointerEvent<HTMLDivElement>) => {
    const state = dragRef.current;
    if (!state || state.pointerId !== e.pointerId) return;
    dragRef.current = null;
    setPinchDots(null);
    if (state.liveAccepted === false) return;
    if (state.mode === "pinch" && state.lastPinch) {
      enqueueLiveInput({ kind: "pinchCancel", ...state.lastPinch });
    } else {
      enqueueLiveInput({ kind: "touchCancel", x: state.lastDevice.x, y: state.lastDevice.y });
    }
  };

  const handleWheel = (e: React.WheelEvent<HTMLDivElement>) => {
    const dims = deviceDimsRef.current;
    if (!activeSerial || !dims || !canvasRef.current) return;
    const rect = canvasRef.current.getBoundingClientRect();
    const pt = mapClientPointToDevice(e.clientX, e.clientY, rect, dims.width, dims.height);
    if (!pt) return;

    // Trackpad two-finger pinch fires WheelEvent with `ctrlKey === true`.
    if (e.ctrlKey && e.deltaY !== 0) {
      const maxRadius = Math.max(60, Math.round(Math.min(dims.width, dims.height) * 0.44));
      const existing = trackpadPinchRef.current;
      const computeAnchorPair = (anchor: DevicePoint, radius: number): PinchPair => ({
        x1: Math.max(0, Math.min(dims.width, Math.round(anchor.x - radius * 0.7))),
        y1: Math.max(0, Math.min(dims.height, Math.round(anchor.y - radius * 0.7))),
        x2: Math.max(0, Math.min(dims.width, Math.round(anchor.x + radius * 0.7))),
        y2: Math.max(0, Math.min(dims.height, Math.round(anchor.y + radius * 0.7))),
      });
      const scheduleFinish = (session: TrackpadPinchSession) => {
        clearTimeout(session.timer);
        session.timer = setTimeout(() => {
          if (trackpadPinchRef.current !== session) return;
          trackpadPinchRef.current = null;
          setPinchDots(null);
          enqueueLiveInput({ kind: "pinchUp", ...session.lastPair });
        }, TRACKPAD_PINCH_IDLE_MS);
      };

      const scaleFactor = Math.exp(-e.deltaY * 0.012);
      if (!existing) {
        const baseRadius = Math.max(40, Math.round(Math.min(dims.width, dims.height) * 0.18));
        const startPair = computeAnchorPair(pt, baseRadius);
        const nextRadius = Math.max(24, Math.min(maxRadius, Math.round(baseRadius * scaleFactor)));
        const nextPair = computeAnchorPair(pt, nextRadius);
        const session: TrackpadPinchSession = {
          anchor: pt,
          radius: nextRadius,
          lastPair: nextPair,
          timer: setTimeout(() => {}, TRACKPAD_PINCH_IDLE_MS),
        };
        trackpadPinchRef.current = session;
        showPinchIndicator(nextPair, dims);
        enqueueLiveInput({ kind: "pinchDown", ...startPair });
        enqueueLiveInput({ kind: "pinchMove", ...nextPair });
        scheduleFinish(session);
      } else {
        existing.radius = Math.max(24, Math.min(maxRadius, Math.round(existing.radius * scaleFactor)));
        existing.lastPair = computeAnchorPair(existing.anchor, existing.radius);
        showPinchIndicator(existing.lastPair, dims);
        enqueueLiveInput({ kind: "pinchMove", ...existing.lastPair });
        scheduleFinish(existing);
      }
      return;
    }

    const { vscroll, hscroll } = wheelEventToAndroidScroll(e.deltaX, e.deltaY, e.deltaMode);
    if (vscroll === 0 && hscroll === 0) return;

    const targetSerial = activeSerial;
    const deltaY = e.deltaY;
    enqueueLiveInput({ kind: "scroll", x: pt.x, y: pt.y, vscroll, hscroll }, (delivered) => {
      if (delivered) return;
      const now = Date.now();
      if (now - wheelFallbackAtRef.current < WHEEL_FALLBACK_THROTTLE_MS) return;
      wheelFallbackAtRef.current = now;
      const delta = Math.round(dims.height * 0.22);
      const dy = deltaY > 0 ? -delta : delta;
      const y2 = Math.max(0, Math.min(dims.height, pt.y + dy));
      void call(commands.androidUiSwipe(targetSerial, pt.x, pt.y, pt.x, y2, 180)).catch(() => {});
    });
  };

  const sendTextInput = (text: string) => {
    if (!activeSerial || !text) return;
    const targetSerial = activeSerial;
    enqueueLiveInput({ kind: "text", text }, (delivered) => {
      if (!delivered) {
        void call(commands.androidUiInputText(targetSerial, text)).catch(() => {});
      }
    });
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (!activeSerial || e.nativeEvent.isComposing) return;
    const mapped = mapKeyboardKeyToAndroid(e.key, e.ctrlKey || e.metaKey || e.altKey, e.shiftKey);
    if (!mapped) return;
    e.preventDefault();
    if (mapped.kind === "key") {
      sendKeyWithMeta(mapped.keycode, mapped.metaState ?? null);
    } else {
      sendTextInput(mapped.text);
    }
  };

  const handlePaste = (e: React.ClipboardEvent<HTMLDivElement>) => {
    if (!activeSerial) return;
    const pasted = e.clipboardData?.getData("text/plain");
    if (!pasted) return;
    e.preventDefault();
    sendTextInput(pasted);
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

  const showScreen = Boolean(meta) && !streamError;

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
        <button type="button" className={styles.ctrlBtn} title="Cycle Stream Resolution" onClick={handleCycleQuality}>
          {qualityDim}p
        </button>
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
        ref={stageRef}
        className={styles.stage}
        tabIndex={0}
        aria-label="Live Android device screen"
        onKeyDown={handleKeyDown}
        onPaste={handlePaste}
        onWheel={handleWheel}
      >
        <div
          className={clsx(styles.screenWrap, !showScreen && styles.screenWrapHidden)}
          onContextMenu={(e) => e.preventDefault()}
          onPointerDown={handlePointerDown}
          onPointerMove={handlePointerMove}
          onPointerUp={handlePointerUp}
          onPointerCancel={handlePointerCancel}
          onLostPointerCapture={handlePointerCancel}
        >
          <canvas
            ref={canvasRef}
            className={styles.screenCanvas}
            style={
              viewport
                ? { width: `${viewport.width}px`, height: `${viewport.height}px` }
                : meta
                  ? { aspectRatio: `${meta.deviceWidth} / ${meta.deviceHeight}` }
                  : undefined
            }
            aria-label="Android live device screen"
          />
          {ripple && (
            <span
              key={ripple.id}
              className={styles.ripple}
              style={{ left: `${ripple.leftPct}%`, top: `${ripple.topPct}%` }}
            />
          )}
          {pinchDots && (
            <>
              <span
                className={styles.pinchDot}
                style={{ left: `${pinchDots.p1LeftPct}%`, top: `${pinchDots.p1TopPct}%` }}
              />
              <span
                className={styles.pinchDot}
                style={{ left: `${pinchDots.p2LeftPct}%`, top: `${pinchDots.p2TopPct}%` }}
              />
            </>
          )}
        </div>

        {streamError ? (
          <div className={styles.errorBox}>
            <span>{streamError}</span>
            <Button
              size="small"
              onClick={() => {
                if (activeSerial) h264FallbackSerialsRef.current.delete(activeSerial);
                setErrorState(null);
                setStreamEpoch((n) => n + 1);
              }}
            >
              <T>Retry</T>
            </Button>
          </div>
        ) : !meta ? (
          <EmptyState title={paused ? "Live preview paused" : "Connecting to device screen…"}>
            <span>
              <T>Click, drag, scroll, or focus and type to control the device directly.</T>
            </span>
          </EmptyState>
        ) : null}

        {viewport && showScreen && <span className={styles.zoomBadge}>{viewport.zoomPct}%</span>}
      </div>

      <div className={styles.statusBar}>
        <span>
          {meta ? `${meta.deviceWidth} × ${meta.deviceHeight}` : activeSerial}
          {meta && !paused
            ? ` · ${meta.codec === "h264" ? "H.264" : "PNG"}${fps !== null && fps > 0 ? ` · ${fps} fps` : ""}`
            : ""}
        </span>
        <span>{paused ? <T>Paused</T> : <T>Live · click, drag or type</T>}</span>
      </div>
    </div>
  );
}
