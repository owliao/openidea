import { describe, expect, it } from "vitest";
import type { AndroidLiveInput } from "@/platform/ipc";
import {
  classifyPointerGesture,
  computeSymmetricPinch,
  createLiveInputQueue,
  decodeBase64ToBytes,
  fitDisplaySize,
  mapClientPointToDevice,
  mapKeyboardKeyToAndroid,
  syncOrientationDimensions,
  wheelEventToAndroidScroll,
} from "./DeviceLivePreview";

describe("DeviceLivePreview interaction and rendering helpers", () => {
  it("maps client coordinates proportionally to native device pixels", () => {
    const pt = mapClientPointToDevice(150, 250, { left: 100, top: 50, width: 200, height: 400 }, 1080, 2400);
    expect(pt).toEqual({ x: 270, y: 1200 });
    expect(mapClientPointToDevice(0, 0, { left: 0, top: 0, width: 0, height: 100 }, 1080, 2400)).toBeNull();
  });

  it("classifies short tap, long press, and swipe gestures", () => {
    const tap = classifyPointerGesture(
      { x: 100, y: 100 },
      { x: 103, y: 102 },
      { x: 500, y: 800 },
      { x: 515, y: 810 },
      90,
    );
    expect(tap).toEqual({ kind: "tap", x: 500, y: 800 });

    const longPress = classifyPointerGesture(
      { x: 100, y: 100 },
      { x: 101, y: 101 },
      { x: 500, y: 800 },
      { x: 505, y: 805 },
      650,
    );
    expect(longPress).toEqual({ kind: "swipe", x1: 500, y1: 800, x2: 500, y2: 800, durationMs: 650 });

    const swipe = classifyPointerGesture(
      { x: 100, y: 300 },
      { x: 100, y: 120 },
      { x: 500, y: 1800 },
      { x: 500, y: 700 },
      240,
    );
    expect(swipe).toEqual({ kind: "swipe", x1: 500, y1: 1800, x2: 500, y2: 700, durationMs: 240 });
  });

  it("maps keyboard input, navigation keys, and modifier shortcuts", () => {
    expect(mapKeyboardKeyToAndroid("Backspace", false)).toEqual({ kind: "key", keycode: 67 });
    expect(mapKeyboardKeyToAndroid("Delete", false)).toEqual({ kind: "key", keycode: 112 });
    expect(mapKeyboardKeyToAndroid("Enter", false)).toEqual({ kind: "key", keycode: 66 });
    expect(mapKeyboardKeyToAndroid("Escape", false)).toEqual({ kind: "key", keycode: 4 });
    expect(mapKeyboardKeyToAndroid("Home", false)).toEqual({ kind: "key", keycode: 122 });
    expect(mapKeyboardKeyToAndroid("a", false)).toEqual({ kind: "text", text: "a" });
    expect(mapKeyboardKeyToAndroid("a", true)).toEqual({ kind: "key", keycode: 29, metaState: 0x1000 });
    expect(mapKeyboardKeyToAndroid("c", true)).toEqual({ kind: "key", keycode: 31, metaState: 0x1000 });
    expect(mapKeyboardKeyToAndroid("z", true, true)).toEqual({ kind: "key", keycode: 54, metaState: 0x1001 });
    expect(mapKeyboardKeyToAndroid("v", true)).toBeNull();
  });

  it("decodes base64 payloads into exact byte arrays", () => {
    const bytes = decodeBase64ToBytes("AQID/w==");
    expect(Array.from(bytes)).toEqual([1, 2, 3, 255]);
  });

  it("fits viewport size preserving exact aspect ratio and syncs orientation", () => {
    expect(fitDisplaySize(400, 800, 1080, 2400)).toEqual({ width: 360, height: 800, zoomPct: 33 });
    expect(fitDisplaySize(300, 900, 1080, 2400)).toEqual({ width: 300, height: 666, zoomPct: 28 });
    expect(fitDisplaySize(0, 800, 1080, 2400)).toBeNull();

    expect(syncOrientationDimensions(1080, 2400, 960, 432)).toEqual({ width: 2400, height: 1080 });
    expect(syncOrientationDimensions(1080, 2400, 432, 960)).toEqual({ width: 1080, height: 2400 });
  });

  it("computes symmetric pinch finger coordinates clamped to device bounds", () => {
    expect(computeSymmetricPinch({ x: 300, y: 600 }, 1080, 2400)).toEqual({
      x1: 300,
      y1: 600,
      x2: 780,
      y2: 1800,
    });
    expect(computeSymmetricPinch({ x: -10, y: 2500 }, 1080, 2400)).toEqual({
      x1: 0,
      y1: 2400,
      x2: 1080,
      y2: 0,
    });
  });

  it("coalesces queued touchMove and pinchMove events while preserving strict FIFO order", async () => {
    const sent: AndroidLiveInput[] = [];
    const resolvers: Array<() => void> = [];
    const q = createLiveInputQueue(
      (ev) =>
        new Promise<boolean>((resolve) => {
          sent.push(ev);
          resolvers.push(() => resolve(true));
        }),
    );

    q.enqueue({ kind: "touchDown", x: 10, y: 20 });
    q.enqueue({ kind: "touchMove", x: 15, y: 25 });
    q.enqueue({ kind: "touchMove", x: 30, y: 40 });
    q.enqueue({ kind: "touchMove", x: 50, y: 60 });
    q.enqueue({ kind: "touchUp", x: 50, y: 60 });

    expect(sent).toEqual([{ kind: "touchDown", x: 10, y: 20 }]);

    const flushMicrotasks = () => new Promise<void>((resolve) => setTimeout(resolve, 0));
    resolvers.shift()?.();
    await flushMicrotasks();
    resolvers.shift()?.();
    await flushMicrotasks();
    resolvers.shift()?.();
    await flushMicrotasks();

    expect(sent).toEqual([
      { kind: "touchDown", x: 10, y: 20 },
      { kind: "touchMove", x: 50, y: 60 },
      { kind: "touchUp", x: 50, y: 60 },
    ]);
  });

  it("converts DOM wheel deltas into Android AXIS_VSCROLL / AXIS_HSCROLL units", () => {
    expect(wheelEventToAndroidScroll(0, 80, 0)).toEqual({ vscroll: -2, hscroll: 0 });
    expect(wheelEventToAndroidScroll(40, -120, 0)).toEqual({ vscroll: 3, hscroll: 1 });
    expect(wheelEventToAndroidScroll(0, 10000, 0)).toEqual({ vscroll: -12, hscroll: 0 });
  });
});
