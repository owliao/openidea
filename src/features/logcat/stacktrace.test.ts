import { describe, expect, it } from "vitest";
import { splitStackMessage } from "./stacktrace";

describe("splitStackMessage", () => {
  it("keeps plain log messages as a single text segment", () => {
    expect(splitStackMessage("Displayed com.example/.MainActivity: +120ms")).toEqual([
      { kind: "text", offset: 0, text: "Displayed com.example/.MainActivity: +120ms" },
    ]);
  });

  it("splits Kotlin and Java stack trace frames into clickable links", () => {
    const line = "\tat com.example.app.MainActivity.onCreate(MainActivity.kt:42)";
    expect(splitStackMessage(line)).toEqual([
      { kind: "text", offset: 0, text: "\tat com.example.app.MainActivity.onCreate(" },
      {
        kind: "frame",
        offset: 42,
        text: "MainActivity.kt:42",
        className: "com.example.app.MainActivity",
        fileName: "MainActivity.kt",
        line: 42,
      },
      { kind: "text", offset: 60, text: ")" },
    ]);
  });

  it("handles inner classes, lambdas and JDK module prefixes", () => {
    const line = "at java.base/java.lang.Thread.run(Thread.java:833)";
    const parts = splitStackMessage(line);
    expect(parts).toEqual([
      { kind: "text", offset: 0, text: "at java.base/java.lang.Thread.run(" },
      {
        kind: "frame",
        offset: 34,
        text: "Thread.java:833",
        className: "java.lang.Thread",
        fileName: "Thread.java",
        line: 833,
      },
      { kind: "text", offset: 49, text: ")" },
    ]);

    const inner = "at com.example.Main$onCreate$1.invoke(Main.kt:19)";
    const innerFrame = splitStackMessage(inner).find((s) => s.kind === "frame");
    expect(innerFrame).toMatchObject({
      className: "com.example.Main$onCreate$1",
      fileName: "Main.kt",
      line: 19,
    });
  });

  it("ignores native and unknown-source stack frames", () => {
    expect(splitStackMessage("\tat android.os.Binder.execTransact(Native Method)")).toEqual([
      { kind: "text", offset: 0, text: "\tat android.os.Binder.execTransact(Native Method)" },
    ]);
    expect(splitStackMessage("\tat a.b.C.d(Unknown Source)")).toEqual([
      { kind: "text", offset: 0, text: "\tat a.b.C.d(Unknown Source)" },
    ]);
  });
});
