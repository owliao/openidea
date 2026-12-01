import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { ApkAnalyzerView } from "./ApkAnalyzerView";

describe("ApkAnalyzerView", () => {
  beforeEach(() => {
    mockIPC((cmd) => {
      if (cmd === "android_apk_inspect") {
        return {
          path: "/p/app/build/outputs/apk/debug/app-debug.apk",
          isAab: false,
          fileSize: 1024 * 512,
          totalRawSize: 1024 * 1024,
          totalCompressedSize: 1024 * 500,
          entryCount: 2,
          categories: [{ category: "dex", rawSize: 500000, compressedSize: 250000, fileCount: 1 }],
          entries: [
            { path: "classes.dex", category: "dex", rawSize: 500000, compressedSize: 250000 },
            { path: "AndroidManifest.xml", category: "manifest", rawSize: 4096, compressedSize: 1200 },
          ],
          dexFiles: [
            {
              name: "classes.dex",
              rawSize: 500000,
              methodCount: 1234,
              classCount: 120,
              fieldCount: 400,
              stringCount: 2000,
              packages: [{ name: "com.example.demo", classCount: 15, methodCount: 180 }],
            },
          ],
          manifest: {
            packageName: "com.example.demo",
            versionName: "1.0.0",
            versionCode: "1",
            minSdk: "24",
            targetSdk: "36",
            permissions: ["android.permission.INTERNET"],
            xml: '<manifest package="com.example.demo"/>',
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

  it("renders archive summary, DEX method breakdown, and decoded manifest", async () => {
    await act(async () => {
      render(
        <ApkAnalyzerView
          input={{ kind: "apk", key: "apk:/p/app.apk", path: "/p/app/build/outputs/apk/debug/app-debug.apk" }}
        />,
      );
    });
    expect(screen.getByText("com.example.demo")).toBeVisible();
    expect(screen.getByText("classes.dex")).toBeVisible();

    fireEvent.click(screen.getByRole("tab", { name: /DEX/ }));
    expect(screen.getByText("180")).toBeVisible();

    fireEvent.click(screen.getByRole("tab", { name: "AndroidManifest.xml" }));
    expect(screen.getByText("android.permission.INTERNET")).toBeVisible();
  });
});
