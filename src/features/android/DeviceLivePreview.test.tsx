import { describe, expect, it } from "vitest";
import { classifyPointerGesture, mapClientPointToDevice, mapKeyboardKeyToAndroid } from "./DeviceLivePreview";

describe("DeviceLivePreview interaction helpers", () => {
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

  it("maps keyboard input to Android keycodes or printable ASCII text", () => {
    expect(mapKeyboardKeyToAndroid("Backspace", false)).toEqual({ kind: "key", keycode: 67 });
    expect(mapKeyboardKeyToAndroid("Enter", false)).toEqual({ kind: "key", keycode: 66 });
    expect(mapKeyboardKeyToAndroid("Escape", false)).toEqual({ kind: "key", keycode: 4 });
    expect(mapKeyboardKeyToAndroid("a", false)).toEqual({ kind: "text", text: "a" });
    expect(mapKeyboardKeyToAndroid("c", true)).toBeNull();
  });
});
