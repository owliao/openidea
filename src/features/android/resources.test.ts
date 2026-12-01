import { describe, expect, it } from "vitest";
import { androidHexToCss, detectAndroidReference } from "./resources";

describe("Android resource navigation helpers", () => {
  it("converts Android #ARGB and #AARRGGBB hex colors to CSS format", () => {
    expect(androidHexToCss("#6200EE")).toBe("#6200EE");
    expect(androidHexToCss("#80FF0000")).toBe("#FF000080");
    expect(androidHexToCss("#8F00")).toBe("#F008");
    expect(androidHexToCss("#xyz")).toBeNull();
  });

  it("detects R.<type>.<name> references in Java and Kotlin", () => {
    const code = "setContentView(R.layout.activity_main)\nval s = getString(R.string.app_name)";
    const hit1 = detectAndroidReference("kotlin", "/p/app/src/main/java/Main.kt", code, code.indexOf("activity_main"));
    expect(hit1).toMatchObject({ kind: "resource", resType: "layout", name: "activity_main" });

    const hit2 = detectAndroidReference("java", "/p/app/src/main/java/Main.java", code, code.indexOf("app_name"));
    expect(hit2).toMatchObject({ kind: "resource", resType: "string", name: "app_name" });
  });

  it("detects @res/ references in XML and skips @android: framework refs", () => {
    const xml = '<TextView android:text="@string/app_name" android:textColor="@android:color/white" />';
    const hit = detectAndroidReference("xml", "/p/app/src/main/res/layout/main.xml", xml, xml.indexOf("app_name"));
    expect(hit).toMatchObject({ kind: "resource", resType: "string", name: "app_name" });

    const fw = detectAndroidReference("xml", "/p/app/src/main/res/layout/main.xml", xml, xml.indexOf("white"));
    expect(fw).toBeNull();
  });

  it("detects activity classes in AndroidManifest.xml", () => {
    const manifest =
      '<manifest package="com.example.demo"><application><activity android:name=".MainActivity" /></application></manifest>';
    const hit = detectAndroidReference(
      "xml",
      "/p/app/src/main/AndroidManifest.xml",
      manifest,
      manifest.indexOf("MainActivity"),
    );
    expect(hit).toMatchObject({ kind: "manifest-class", fqn: "com.example.demo.MainActivity" });
  });
});
