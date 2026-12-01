import { describe, expect, it } from "vitest";
import { lintIssuesToDiagnosticsByPath } from "./lint";

describe("lintIssuesToDiagnosticsByPath", () => {
  it("groups Android Lint issues by file path with normalized severities and codes", () => {
    const grouped = lintIssuesToDiagnosticsByPath([
      {
        id: "HardcodedText",
        severity: "warning",
        message: "Hardcoded string",
        category: "Internationalization",
        explanation: null,
        path: "/p/app/src/main/res/layout/main.xml",
        line: 11,
        col: 8,
      },
      {
        id: "MissingPermission",
        severity: "error",
        message: "Missing permission",
        category: "Correctness",
        explanation: null,
        path: "/p/app/src/main/java/Main.java",
        line: 39,
        col: 4,
      },
    ]);

    expect(grouped.size).toBe(2);
    const xmlDiag = grouped.get("/p/app/src/main/res/layout/main.xml")![0]!;
    expect(xmlDiag.severity).toBe("warning");
    expect(xmlDiag.code).toBe("HardcodedText");
    expect(xmlDiag.source).toBe("android-lint");
    expect(xmlDiag.range.start).toEqual({ line: 11, col: 8 });

    const javaDiag = grouped.get("/p/app/src/main/java/Main.java")![0]!;
    expect(javaDiag.severity).toBe("error");
    expect(javaDiag.code).toBe("MissingPermission");
  });
});
