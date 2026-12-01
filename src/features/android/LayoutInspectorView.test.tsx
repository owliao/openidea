import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { useAndroidDevices } from "@/workbench/androidDevices";
import { LayoutInspectorView, hitTestUiNode } from "./LayoutInspectorView";

describe("LayoutInspectorView", () => {
  beforeEach(() => {
    useAndroidDevices.setState({
      devices: [
        {
          serial: "emulator-5554",
          state: "device",
          model: "Pixel_9",
          product: null,
          device: null,
          transportId: "1",
        },
      ],
      avds: [],
      preferred: "emulator-5554",
      loaded: true,
      error: null,
      root: null,
      busy: null,
    });
    mockIPC((cmd) => {
      if (cmd === "android_devices") return useAndroidDevices.getState().devices;
      if (cmd === "android_avds") return [];
      if (cmd === "android_ui_snapshot") {
        return {
          serial: "emulator-5554",
          screenshotBase64: "iVBORw0KGgo=",
          width: 1080,
          height: 2400,
          root: {
            id: 1,
            className: "android.widget.FrameLayout",
            resourceId: "",
            text: "",
            contentDesc: "",
            packageName: "com.example.demo",
            clickable: false,
            enabled: true,
            focused: false,
            bounds: [0, 0, 1080, 2400],
            children: [
              {
                id: 2,
                className: "android.widget.Button",
                resourceId: "com.example.demo:id/submit_btn",
                text: "Submit",
                contentDesc: "",
                packageName: "com.example.demo",
                clickable: true,
                enabled: true,
                focused: false,
                bounds: [100, 200, 500, 320],
                children: [],
              },
            ],
          },
        };
      }
      return null;
    });
  });

  afterEach(() => {
    cleanup();
    clearMocks();
  });

  it("captures snapshot, selects UI nodes and hit-tests smallest containing bounds", async () => {
    await act(async () => void render(<LayoutInspectorView />));
    await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Capture" })));

    expect(screen.getByText("#submit_btn")).toBeVisible();
    fireEvent.click(screen.getByText("#submit_btn"));
    expect(screen.getByText("com.example.demo:id/submit_btn")).toBeVisible();

    const hit = hitTestUiNode(
      [
        {
          depth: 0,
          node: {
            id: 1,
            className: "FrameLayout",
            resourceId: "",
            text: "",
            contentDesc: "",
            packageName: "",
            clickable: false,
            enabled: true,
            focused: false,
            bounds: [0, 0, 1080, 2400],
            children: [],
          },
        },
        {
          depth: 1,
          node: {
            id: 2,
            className: "Button",
            resourceId: "id/btn",
            text: "Go",
            contentDesc: "",
            packageName: "",
            clickable: true,
            enabled: true,
            focused: false,
            bounds: [100, 200, 300, 280],
            children: [],
          },
        },
      ],
      150,
      240,
    );
    expect(hit?.id).toBe(2);
  });
});
