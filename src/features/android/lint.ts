/**
 * Runs Gradle Android Lint for the active Android module & build variant and publishes all
 * reported issues into OpenIDEA's inline editor diagnostics and Problems tool window.
 */
import type { Diagnostic, Severity } from "@/bindings";
import { setFileDiagnostics } from "@/editor/lsp/diagnostics";
import { useBuildModel } from "@/platform/buildModel";
import { tx } from "@/platform/i18n";
import { call, commands, isTauri, type AndroidLintIssue } from "@/platform/ipc";
import { activeAndroidVariant, androidModulesOf } from "@/workbench/androidVariants";
import { notifications, toolWindowService } from "@/workbench/contributions";

const LINT_SOURCE = "android-lint";
const publishedPaths = new Set<string>();

function toSeverity(raw: string): Severity {
  if (raw === "error") return "error";
  if (raw === "warning") return "warning";
  return "info";
}

export function lintIssuesToDiagnosticsByPath(issues: readonly AndroidLintIssue[]): Map<string, Diagnostic[]> {
  const map = new Map<string, Diagnostic[]>();
  for (const issue of issues) {
    const list = map.get(issue.path) ?? [];
    list.push({
      range: {
        start: { line: issue.line, col: issue.col },
        end: { line: issue.line, col: issue.col + 1 },
      },
      severity: toSeverity(issue.severity),
      message: issue.category ? `[${issue.category}] ${issue.message}` : issue.message,
      source: LINT_SOURCE,
      code: issue.id || null,
      server: LINT_SOURCE,
    });
    map.set(issue.path, list);
  }
  return map;
}

export function clearAndroidLintDiagnostics(): void {
  for (const path of publishedPaths) {
    setFileDiagnostics(path, LINT_SOURCE, []);
  }
  publishedPaths.clear();
}

export function publishAndroidLintIssues(issues: readonly AndroidLintIssue[]): { errors: number; warnings: number } {
  const byPath = lintIssuesToDiagnosticsByPath(issues);
  for (const prev of publishedPaths) {
    if (!byPath.has(prev)) setFileDiagnostics(prev, LINT_SOURCE, []);
  }
  publishedPaths.clear();
  for (const [path, items] of byPath) {
    setFileDiagnostics(path, LINT_SOURCE, items);
    publishedPaths.add(path);
  }
  let errors = 0;
  let warnings = 0;
  for (const issue of issues) {
    if (issue.severity === "error") errors++;
    else if (issue.severity === "warning") warnings++;
  }
  return { errors, warnings };
}

export async function runAndroidLint(): Promise<void> {
  if (!isTauri()) return;
  const mods = androidModulesOf(useBuildModel.getState().model);
  const target = mods.find((m) => m.info.kind === "application") ?? mods[0];
  if (!target) {
    notifications().notify({
      group: "android",
      level: "warning",
      title: "No Android module found",
    });
    return;
  }
  const variant = activeAndroidVariant(target)?.name ?? "debug";
  const modPath = target.path;
  notifications().notify({
    group: "android",
    level: "info",
    title: tx`Running Android Lint (${modPath}, ${variant})…`,
  });
  try {
    const issues = await call(commands.androidRunLint(modPath, variant));
    const { errors, warnings } = publishAndroidLintIssues(issues);
    if (issues.length > 0) {
      toolWindowService().show("problems", true);
    }
    const count = issues.length;
    notifications().notify({
      group: "android",
      level: errors > 0 ? "warning" : "info",
      title: "Android Lint finished",
      body: tx`${errors} errors, ${warnings} warnings (${count} total)`,
    });
  } catch (e) {
    notifications().notify({
      group: "android",
      level: "error",
      title: "Android Lint failed",
      body: e instanceof Error ? e.message : String(e),
    });
  }
}
