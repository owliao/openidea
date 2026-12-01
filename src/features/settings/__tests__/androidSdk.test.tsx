import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import type { AndroidSdkInfo } from "@/platform/ipc";

const sdkAndroidAt = vi.fn();

vi.mock("@/platform/ipc", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/platform/ipc")>();
  return {
    ...real,
    isTauri: () => true,
    commands: {
      ...real.commands,
      sdkDetect: vi.fn(async () => ({ status: "ok", data: [] })),
      sdkAndroidAt: (...args: unknown[]) => sdkAndroidAt(...args),
    },
  };
});

import { DEFAULT_SETTINGS } from "../model/schema";
import { useSettingsDialog } from "../model/staging";
import { PageContext } from "../components/context";
import { AndroidPage } from "../languages/LanguagePages";
import { useSdks } from "../languages/api";

const VALID_SDK: AndroidSdkInfo = {
  root: "/Users/dev/Library/Android/sdk",
  source: "defaultLocation",
  adb: "/Users/dev/Library/Android/sdk/platform-tools/adb",
  emulator: "/Users/dev/Library/Android/sdk/emulator/emulator",
  sdkmanager: "/Users/dev/Library/Android/sdk/cmdline-tools/latest/bin/sdkmanager",
  avdmanager: "/Users/dev/Library/Android/sdk/cmdline-tools/latest/bin/avdmanager",
  platforms: ["android-36", "android-35"],
  buildTools: ["36.0.0", "35.0.0"],
  ndkVersions: ["27.2.12479018"],
};

const PAGE_CTX = { pageId: "languages.android", scope: "project" } as const;

function renderAndroidPage(sdkPath = "") {
  const base = structuredClone(DEFAULT_SETTINGS);
  base.languages.android.sdk = sdkPath;
  useSettingsDialog.setState({
    base,
    globalBase: base,
    staged: {},
  });
  return render(
    <PageContext.Provider value={PAGE_CTX}>
      <AndroidPage />
    </PageContext.Provider>,
  );
}

beforeEach(() => {
  sdkAndroidAt.mockReset();
  useSdks.setState({ byKind: {}, loading: {}, errors: {} });
});

afterEach(() => {
  useSettingsDialog.setState({ staged: {} });
});

describe("Settings › Languages & Frameworks › Android SDK", () => {
  it("renders detected Android SDK tools, platforms, build-tools and NDK", async () => {
    sdkAndroidAt.mockResolvedValue({ status: "ok", data: VALID_SDK });
    renderAndroidPage();

    await waitFor(() => {
      expect(screen.getByText("Detected SDK")).toBeInTheDocument();
    });
    expect(screen.getByText("~/Library/Android/sdk")).toBeInTheDocument();
    expect(screen.getByText("sdkmanager, avdmanager")).toBeInTheDocument();
    expect(screen.getByText("android-36, android-35")).toBeInTheDocument();
    expect(screen.getByText("36.0.0, 35.0.0")).toBeInTheDocument();
    expect(screen.getByText("27.2.12479018")).toBeInTheDocument();
  });

  it("reports when a configured folder is not a valid Android SDK", async () => {
    sdkAndroidAt.mockResolvedValue({ status: "ok", data: null });
    renderAndroidPage("/tmp/not-an-sdk");

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(
      "Not an Android SDK: this folder has no platform-tools, platforms, build-tools, cmdline-tools or emulator.",
    );
    expect(screen.queryByText("Detected SDK")).not.toBeInTheDocument();
  });

  it("reports when no Android SDK is detected automatically", async () => {
    sdkAndroidAt.mockResolvedValue({ status: "ok", data: null });
    renderAndroidPage("");

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Android SDK was not found. Install it or set ANDROID_HOME.");
  });
});
