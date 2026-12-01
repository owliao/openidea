/**
 * Detects clickable Java/Kotlin/JVM stack frames inside Logcat messages and resolves them to
 * project or library sources in the editor.
 */
import { tx } from "@/platform/i18n";
import { call, commands, nextRequestId } from "@/platform/ipc";
import { editorService, notifications } from "@/workbench/contributions";

export interface StackFrameRef {
  className: string;
  fileName: string;
  line: number;
}

export type StackSegment =
  | { kind: "text"; offset: number; text: string }
  | ({ kind: "frame"; offset: number; text: string } & StackFrameRef);

/**
 * Matches standard JVM / ART stack trace frames such as:
 *   at com.example.app.MainActivity.onCreate(MainActivity.kt:42)
 *   at java.base/java.lang.Thread.run(Thread.java:833)
 * Avoids regex lookbehind for Safari / WebKit 15.4 compatibility.
 */
const FRAME_RE =
  /\bat\s+(?:[\w.$]+\/)?([A-Za-z_][\w.$]*)\.([^(\s]+)\(([A-Za-z0-9_$.-]+\.(?:kt|kts|java|groovy|scala)):(\d+)\)/g;

const TYPE_KINDS = new Set(["class", "interface", "enum", "struct", "trait"]);

export function splitStackMessage(message: string): StackSegment[] {
  if (!message.includes("(") || !message.includes(":")) return [{ kind: "text", offset: 0, text: message }];
  FRAME_RE.lastIndex = 0;
  const segments: StackSegment[] = [];
  let cursor = 0;
  let match: RegExpExecArray | null;
  while ((match = FRAME_RE.exec(message)) !== null) {
    const full = match[0];
    const className = match[1]!;
    const fileName = match[3]!;
    const line = Number(match[4]);
    const label = `${fileName}:${match[4]}`;
    const labelOffset = full.lastIndexOf(label);
    if (labelOffset < 0 || !Number.isInteger(line) || line <= 0) continue;

    const linkStart = match.index + labelOffset;
    const linkEnd = linkStart + label.length;
    if (linkStart > cursor) segments.push({ kind: "text", offset: cursor, text: message.slice(cursor, linkStart) });
    segments.push({ kind: "frame", offset: linkStart, text: label, className, fileName, line });
    cursor = linkEnd;
  }
  if (!segments.length) return [{ kind: "text", offset: 0, text: message }];
  if (cursor < message.length) segments.push({ kind: "text", offset: cursor, text: message.slice(cursor) });
  return segments;
}

function packageOf(className: string): string {
  const outer = className.split("$")[0] ?? className;
  return outer.includes(".") ? outer.slice(0, outer.lastIndexOf(".")) : "";
}

async function declaresPackage(path: string, pkg: string): Promise<boolean> {
  try {
    const text = (await call(commands.fsReadText(path))).slice(0, 20_000);
    const declared = /^\s*package\s+([\w.`]+)/m.exec(text)?.[1]?.replace(/`/g, "") ?? "";
    return declared === pkg;
  } catch {
    return false;
  }
}

async function findLibraryClass(className: string): Promise<string | null> {
  const outer = className.split("$")[0] ?? className;
  const simple = outer.slice(outer.lastIndexOf(".") + 1);
  const pkg = packageOf(outer);
  try {
    const symbols = await call(commands.lspWorkspaceSymbols(nextRequestId(), simple));
    const hit = symbols.find((s) => s.name === simple && TYPE_KINDS.has(s.kind) && (s.container ?? "") === pkg);
    return hit ? (hit.location.uri ?? hit.location.path) : null;
  } catch {
    return null;
  }
}

export async function resolveStackFrame(frame: StackFrameRef): Promise<string | null> {
  const pkg = packageOf(frame.className);
  const pkgSuffix = pkg ? `${pkg.replace(/\./g, "/")}/${frame.fileName}` : frame.fileName;
  try {
    const hits = await call(commands.findFilesNamed(frame.fileName));
    const exact = hits.find((p) => p === pkgSuffix || p.endsWith(`/${pkgSuffix}`));
    if (exact) return exact;
    if (pkg) {
      const checked = await Promise.all(hits.map(async (path) => ((await declaresPackage(path, pkg)) ? path : null)));
      const matched = checked.find((p): p is string => p !== null);
      if (matched) return matched;
    } else if (hits.length > 0) {
      return hits[0]!;
    }
  } catch {
    // Fall through to library symbol lookup.
  }
  return findLibraryClass(frame.className);
}

export async function openStackFrame(frame: StackFrameRef): Promise<void> {
  const path = await resolveStackFrame(frame);
  if (!path) {
    const outer = frame.className.split("$")[0] ?? frame.className;
    notifications().notify({
      group: "logcat",
      level: "info",
      title: "No sources for this class",
      body: tx`${outer} is not part of the project, and no library sources are available for it.`,
      key: "logcat-stack-link",
    });
    return;
  }
  await editorService().openFile(path, {
    selection: { line: Math.max(0, frame.line - 1), col: 0 },
    focus: true,
  });
}
