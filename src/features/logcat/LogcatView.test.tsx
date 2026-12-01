import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { useBuildModel } from "@/platform/buildModel";
import type { AndroidDevice, IdeError, BootedSimulator, LogcatLine, RequestId } from "@/platform/ipc";
import { LogcatView } from "./LogcatView";
import { resetLogcat, useLogcat } from "./store";

const devices: AndroidDevice[] = ["A", "B"].map((serial) => ({
  serial,
  state: "device",
  model: null,
  product: null,
  device: null,
  transportId: null,
}));

interface Stream {
  serial: string;
  request: RequestId;
  onLines: Channel<LogcatLine[]>;
  finish: () => void;
  fail: (error: IdeError) => void;
}

function append(stream: Stream, message: string) {
  stream.onLines.onmessage([{ time: "11-04 12:52:39.123", pid: 1, tid: 1, level: "info", tag: "test", message }]);
}

const messages = () => useLogcat.getState().lines.map((line) => line.message);

describe("Logcat streams", () => {
  let streams: Stream[];
  let cancelled: RequestId[];
  let simulators: BootedSimulator[];

  beforeEach(() => {
    resetLogcat();
    streams = [];
    cancelled = [];
    simulators = [];
    mockIPC((cmd, args) => {
      if (cmd === "android_devices") return devices;
      if (cmd === "android_process_map") return { 101: "com.example.demo", 202: "com.android.systemui" };
      if (cmd === "ios_booted_simulators") return simulators;
      if (cmd === "ios_simulator_log") {
        const { udid, ...rest } = args as { udid: string; request: RequestId; onLines: Channel<LogcatLine[]> };
        return new Promise<null>((resolve, reject) => {
          streams.push({ ...rest, serial: `ios:${udid}`, finish: () => resolve(null), fail: reject });
        });
      }
      if (cmd === "android_logcat") {
        return new Promise<null>((resolve, reject) => {
          streams.push({ ...(args as Omit<Stream, "finish" | "fail">), finish: () => resolve(null), fail: reject });
        });
      }
      if (cmd === "cancel_request") cancelled.push((args as { id: RequestId }).id);
    });
  });

  afterEach(async () => {
    cleanup();
    await act(async () => streams.forEach((stream) => stream.finish()));
    clearMocks();
    resetLogcat();
  });

  it("ignores the previous device's batches and cancellation, including while paused", async () => {
    await act(async () => void render(<LogcatView />));
    const first = streams[0]!;
    act(() => append(first, "Device A before switch"));
    expect(messages()).toEqual(["Device A before switch"]);

    fireEvent.click(screen.getByRole("button", { name: "Device" }));
    fireEvent.click(screen.getByRole("option", { name: "B" }));
    const second = streams[1]!;
    expect(second.serial).toBe("B");
    expect(cancelled).toEqual([first.request]);
    expect(messages()).toEqual([]);

    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    act(() => {
      append(second, "Current device B");
      append(first, "Late device A");
    });
    await act(async () => first.fail({ kind: "cancelled", message: "Cancelled", data: null }));
    expect(screen.getByText("Streaming")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Resume" }));
    expect(messages()).toEqual(["Current device B"]);
  });

  it.each(["completion", "error"])("ignores a closed stream's %s after reopening the same device", async (terminal) => {
    await act(async () => void render(<LogcatView />));
    const first = streams[0]!;
    act(() => append(first, "Existing buffer"));
    cleanup();
    await act(async () => void render(<LogcatView />));
    const second = streams[1]!;
    expect(second.serial).toBe(first.serial);
    expect(cancelled).toEqual([first.request]);

    await act(async () => {
      append(first, "Late from closed stream");
      if (terminal === "completion") first.finish();
      else first.fail({ kind: "internal", message: "Old connection failed", data: null });
      append(second, "Reopened stream");
    });
    expect(messages()).toEqual(["Existing buffer", "Reopened stream"]);
    expect(screen.getByText("Streaming")).toBeVisible();
    await act(async () => second.finish());
    expect(screen.getByText("Idle")).toBeVisible();
  });

  it("streams a booted simulator from the same picker and drops it once it shuts down", async () => {
    simulators = [{ udid: "SIM-1", name: "iPhone Air", runtime: "iOS 27.0" }];
    await act(async () => void render(<LogcatView />));
    const android = streams[0]!;
    fireEvent.click(screen.getByRole("button", { name: "Device" }));
    fireEvent.click(screen.getByRole("option", { name: /iPhone Air \(iOS 27.0 Simulator\)/ }));
    const sim = streams[1]!;
    expect(sim.serial).toBe("ios:SIM-1");
    expect(cancelled).toEqual([android.request]);
    act(() => append(sim, "from the simulator"));
    expect(messages()).toEqual(["from the simulator"]);

    simulators = [];
    await act(async () => sim.finish());
    expect(useLogcat.getState().serial).toBe("A");
  });

  it("populates Android process names for package:mine filtering", async () => {
    useBuildModel.setState({
      model: {
        gradle: [
          {
            dir: "",
            name: "demo",
            projects: [
              {
                path: ":app",
                name: "app",
                dir: "app",
                sourceDirs: [],
                testDirs: [],
                resourceDirs: [],
                testResourceDirs: [],
                dependencies: [],
                tasks: [],
                android: {
                  kind: "application",
                  namespace: "com.example.demo",
                  applicationId: "com.example.demo",
                  compileSdk: "35",
                  minSdk: 24,
                  targetSdk: 35,
                  defaultVariant: "debug",
                  variants: [],
                },
              },
            ],
          },
        ],
      } as never,
    });
    await act(async () => void render(<LogcatView />));
    const stream = streams[0]!;
    act(() => {
      stream.onLines.onmessage([
        { time: "11-04 12:52:39.123", pid: 101, tid: 101, level: "info", tag: "App", message: "mine line" },
        { time: "11-04 12:52:39.124", pid: 202, tid: 202, level: "info", tag: "Sys", message: "other line" },
      ]);
    });
    fireEvent.change(screen.getByRole("textbox", { name: "Filter log lines" }), {
      target: { value: "package:mine" },
    });
    expect(screen.getByText("1 / 2")).toBeVisible();
    useBuildModel.setState({ model: null });
  });
});
