/**
 * Android resource & Manifest editor integration:
 *  - Bidirectional Go to Definition / Cmd+Click for `R.<type>.<name>` in Java/Kotlin,
 *    `@<type>/<name>` in XML, and `android:name=".MainActivity"` in `AndroidManifest.xml`.
 *  - Inline color swatches for Android `#RGB` / `#ARGB` / `#RRGGBB` / `#AARRGGBB` literals in XML.
 */
import type { CompletionContext, CompletionResult, CompletionSource } from "@codemirror/autocomplete";
import { EditorState, RangeSetBuilder } from "@codemirror/state";
import { Decoration, EditorView, ViewPlugin, WidgetType, type DecorationSet, type ViewUpdate } from "@codemirror/view";
import {
  CONTRIBUTED_DEFINITION,
  registerEditorContribution,
  registerNavigationProvider,
  type ContributedDefinition,
} from "@/editor/api";
import { docOf } from "@/editor/lsp/lsp";
import { locationItems, navigateTo } from "@/editor/lsp/navigation";
import { caretAnchor, openPopup } from "@/editor/lsp/popupStore";
import { useBuildModel } from "@/platform/buildModel";
import { tx } from "@/platform/i18n";
import { call, commands, type AndroidResourceEntry, type Location } from "@/platform/ipc";
import { gitRevisionOf } from "@/platform/virtualDocs";
import { androidModulesOf } from "@/workbench/androidVariants";

export interface ResourceRefHit {
  kind: "resource";
  resType: string;
  name: string;
  from: number;
  to: number;
}

export interface ManifestClassHit {
  kind: "manifest-class";
  fqn: string;
  from: number;
  to: number;
}

export type AndroidNavHit = ResourceRefHit | ManifestClassHit;

const JAVA_KT_RES_RE = /\bR\.([a-z][a-z0-9_]*)\.([A-Za-z_][A-Za-z0-9_]*)\b/g;
const XML_RES_RE = /@(?:\+)?([a-z][a-z0-9_]*)\/([A-Za-z0-9_.]+)/g;
const MANIFEST_CLASS_RE = /android:name\s*=\s*"([^"]+)"/g;
const ANDROID_HEX_RE = /#([0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})\b/g;

/** Converts an Android hex color (`#ARGB` or `#AARRGGBB` or `#RGB`/`#RRGGBB`) into valid CSS color. */
export function androidHexToCss(hex: string): string | null {
  const raw = hex.startsWith("#") ? hex.slice(1) : hex;
  if (!/^[0-9a-fA-F]+$/.test(raw)) return null;
  if (raw.length === 3 || raw.length === 6) return `#${raw}`;
  if (raw.length === 4) {
    // Android #ARGB -> CSS #RGBA
    return `#${raw[1]}${raw[2]}${raw[3]}${raw[0]}`;
  }
  if (raw.length === 8) {
    // Android #AARRGGBB -> CSS #RRGGBBAA
    return `#${raw.slice(2)}${raw.slice(0, 2)}`;
  }
  return null;
}

/** Detects `R.<type>.<name>` in Java/Kotlin, `@<type>/<name>` in XML, or `android:name` in Manifest. */
export function detectAndroidReference(
  language: string,
  path: string,
  text: string,
  offset: number,
  defaultPackage?: string,
): AndroidNavHit | null {
  // Inspect only the current line for speed and clarity.
  const lineStart = text.lastIndexOf("\n", Math.max(0, offset - 1)) + 1;
  const lineEndIdx = text.indexOf("\n", offset);
  const lineEnd = lineEndIdx < 0 ? text.length : lineEndIdx;
  const line = text.slice(lineStart, lineEnd);
  const rel = offset - lineStart;

  if (language === "java" || language === "kotlin") {
    JAVA_KT_RES_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = JAVA_KT_RES_RE.exec(line)) !== null) {
      const start = m.index;
      const end = start + m[0].length;
      if (rel >= start && rel <= end) {
        return {
          kind: "resource",
          resType: m[1]!,
          name: m[2]!,
          from: lineStart + start,
          to: lineStart + end,
        };
      }
    }
    return null;
  }

  if (language === "xml") {
    XML_RES_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = XML_RES_RE.exec(line)) !== null) {
      // Skip framework references like `@android:color/white`.
      const full = m[0];
      if (full.includes(":")) continue;
      const start = m.index;
      const end = start + full.length;
      if (rel >= start && rel <= end) {
        return {
          kind: "resource",
          resType: m[1]!,
          name: m[2]!,
          from: lineStart + start,
          to: lineStart + end,
        };
      }
    }

    if (path.endsWith("AndroidManifest.xml")) {
      MANIFEST_CLASS_RE.lastIndex = 0;
      let cm: RegExpExecArray | null;
      while ((cm = MANIFEST_CLASS_RE.exec(line)) !== null) {
        const val = cm[1]!;
        const valStart = cm.index + cm[0].indexOf(val);
        const valEnd = valStart + val.length;
        if (rel >= valStart && rel <= valEnd) {
          if (val.startsWith("android.permission.") || val.startsWith("android.intent.")) return null;
          let pkg = defaultPackage ?? "";
          const pkgMatch = /\bpackage\s*=\s*"([^"]+)"/.exec(text);
          if (pkgMatch?.[1]) pkg = pkgMatch[1];
          const fqn = val.startsWith(".")
            ? pkg
              ? `${pkg}${val}`
              : val.slice(1)
            : val.includes(".")
              ? val
              : pkg
                ? `${pkg}.${val}`
                : val;
          return {
            kind: "manifest-class",
            fqn,
            from: lineStart + valStart,
            to: lineStart + valEnd,
          };
        }
      }
    }
  }

  return null;
}

async function resolveManifestClass(fqn: string): Promise<Location[]> {
  const simple = fqn.includes(".") ? fqn.slice(fqn.lastIndexOf(".") + 1) : fqn;
  const pkgPath = fqn.replace(/\./g, "/");
  const candidates = await Promise.all([
    call(commands.findFilesNamed(`${simple}.kt`)).catch(() => []),
    call(commands.findFilesNamed(`${simple}.java`)).catch(() => []),
  ]);
  const all = [...candidates[0], ...candidates[1]];
  const exact = all.filter((p) => p.endsWith(`/${pkgPath}.kt`) || p.endsWith(`/${pkgPath}.java`));
  const chosen = exact.length ? exact : all;
  return chosen.map((path) => ({
    path,
    range: { start: { line: 0, col: 0 }, end: { line: 0, col: 0 } },
  }));
}

async function resolveHit(hit: AndroidNavHit): Promise<Location[]> {
  if (hit.kind === "manifest-class") {
    return resolveManifestClass(hit.fqn);
  }
  const entries = await call(commands.androidResolveResource(hit.resType, hit.name)).catch(() => []);
  return entries.map((entry) => ({
    path: entry.path,
    range: {
      start: { line: entry.line, col: entry.col },
      end: { line: entry.line, col: entry.col + entry.name.length },
    },
  }));
}

function projectDefaultPackage(): string {
  const mods = androidModulesOf(useBuildModel.getState().model);
  for (const mod of mods) {
    if (mod.info.namespace) return mod.info.namespace;
    if (mod.info.applicationId) return mod.info.applicationId;
  }
  return "";
}

class ColorSwatchWidget extends WidgetType {
  constructor(private readonly cssColor: string) {
    super();
  }
  override eq(other: ColorSwatchWidget) {
    return this.cssColor === other.cssColor;
  }
  toDOM() {
    const span = document.createElement("span");
    span.setAttribute("aria-hidden", "true");
    span.style.display = "inline-block";
    span.style.width = "10px";
    span.style.height = "10px";
    span.style.marginRight = "4px";
    span.style.verticalAlign = "middle";
    span.style.borderRadius = "2px";
    span.style.border = "1px solid var(--border)";
    span.style.backgroundColor = this.cssColor;
    return span;
  }
}

function buildColorDecorations(view: EditorView): DecorationSet {
  const builder = new RangeSetBuilder<Decoration>();
  for (const { from, to } of view.visibleRanges) {
    const slice = view.state.doc.sliceString(from, to);
    ANDROID_HEX_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = ANDROID_HEX_RE.exec(slice)) !== null) {
      const css = androidHexToCss(m[0]);
      if (!css) continue;
      const pos = from + m.index;
      builder.add(pos, pos, Decoration.widget({ widget: new ColorSwatchWidget(css), side: -1 }));
    }
  }
  return builder.finish();
}

const xmlColorSwatches = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet;
    constructor(view: EditorView) {
      this.decorations = buildColorDecorations(view);
    }
    update(update: ViewUpdate) {
      if (update.docChanged || update.viewportChanged) {
        this.decorations = buildColorDecorations(update.view);
      }
    }
  },
  { decorations: (v) => v.decorations },
);

async function showTargets(view: EditorView, offset: number, targets: Location[]) {
  if (targets.length === 1) {
    await navigateTo(targets[0]!);
    return;
  }
  const items = await locationItems(targets);
  openPopup({
    kind: "list",
    anchor: caretAnchor(view, offset),
    title: tx`Choose Declaration`,
    items,
  });
}

export const ANDROID_PERMISSIONS: readonly string[] = [
  "android.permission.ACCESS_COARSE_LOCATION",
  "android.permission.ACCESS_FINE_LOCATION",
  "android.permission.ACCESS_NETWORK_STATE",
  "android.permission.ACCESS_WIFI_STATE",
  "android.permission.BLUETOOTH",
  "android.permission.BLUETOOTH_ADMIN",
  "android.permission.BLUETOOTH_CONNECT",
  "android.permission.BLUETOOTH_SCAN",
  "android.permission.CAMERA",
  "android.permission.CHANGE_NETWORK_STATE",
  "android.permission.CHANGE_WIFI_STATE",
  "android.permission.FOREGROUND_SERVICE",
  "android.permission.FOREGROUND_SERVICE_DATA_SYNC",
  "android.permission.FOREGROUND_SERVICE_LOCATION",
  "android.permission.FOREGROUND_SERVICE_MEDIA_PLAYBACK",
  "android.permission.INTERNET",
  "android.permission.NFC",
  "android.permission.POST_NOTIFICATIONS",
  "android.permission.READ_CALENDAR",
  "android.permission.READ_CONTACTS",
  "android.permission.READ_EXTERNAL_STORAGE",
  "android.permission.READ_MEDIA_AUDIO",
  "android.permission.READ_MEDIA_IMAGES",
  "android.permission.READ_MEDIA_VIDEO",
  "android.permission.READ_PHONE_STATE",
  "android.permission.RECEIVE_BOOT_COMPLETED",
  "android.permission.RECORD_AUDIO",
  "android.permission.REQUEST_INSTALL_PACKAGES",
  "android.permission.SCHEDULE_EXACT_ALARM",
  "android.permission.SYSTEM_ALERT_WINDOW",
  "android.permission.USE_BIOMETRIC",
  "android.permission.VIBRATE",
  "android.permission.WAKE_LOCK",
  "android.permission.WRITE_EXTERNAL_STORAGE",
];

let cachedResources: { at: number; items: AndroidResourceEntry[] } | null = null;

async function loadProjectResources(): Promise<AndroidResourceEntry[]> {
  const now = Date.now();
  if (cachedResources && now - cachedResources.at < 5000) return cachedResources.items;
  const items = await call(commands.androidResources()).catch(() => []);
  cachedResources = { at: now, items };
  return items;
}

/** CodeMirror completion source for `AndroidManifest.xml` permissions and XML `@<type>/<name>` references. */
export function androidXmlCompletionSource(
  path: string,
  fetchResources: () => Promise<AndroidResourceEntry[]> = loadProjectResources,
): CompletionSource {
  return async (context: CompletionContext): Promise<CompletionResult | null> => {
    const line = context.state.doc.lineAt(context.pos);
    const before = line.text.slice(0, context.pos - line.from);

    if (path.endsWith("AndroidManifest.xml")) {
      const permMatch = /<uses-permission[^>]*android:name\s*=\s*"([A-Za-z0-9_.]*)$/.exec(before);
      if (permMatch) {
        const prefix = permMatch[1] ?? "";
        const from = context.pos - prefix.length;
        const lower = prefix.toLowerCase();
        const options = ANDROID_PERMISSIONS.filter((p) => p.toLowerCase().includes(lower)).map((p) => ({
          label: p,
          type: "constant",
          detail: "Android permission",
        }));
        return options.length ? { from, options } : null;
      }
    }

    const resMatch = /@([a-z][a-z0-9_]*)\/([A-Za-z0-9_.]*)$/.exec(before);
    if (resMatch) {
      const resType = resMatch[1]!;
      const prefix = resMatch[2] ?? "";
      const from = context.pos - prefix.length;
      const entries = await fetchResources();
      const seen = new Set<string>();
      const lower = prefix.toLowerCase();
      const options = [];
      for (const e of entries) {
        if (e.resType !== resType) continue;
        if (seen.has(e.name)) continue;
        if (lower && !e.name.toLowerCase().includes(lower)) continue;
        seen.add(e.name);
        options.push({
          label: e.name,
          type: "variable",
          detail: e.value ?? `@${resType}/${e.name}`,
        });
      }
      return options.length ? { from, options } : null;
    }

    return null;
  };
}

export function registerAndroidResources(): () => void {
  const offNav = registerNavigationProvider(async (view, offset) => {
    const doc = docOf(view);
    if (!doc || doc.virtual || gitRevisionOf(doc.path)) return null;
    if (doc.language !== "java" && doc.language !== "kotlin" && doc.language !== "xml") return null;
    const hit = detectAndroidReference(
      doc.language,
      doc.path,
      view.state.doc.toString(),
      offset,
      projectDefaultPackage(),
    );
    if (!hit) return null;
    const targets = await resolveHit(hit);
    return targets.length ? { from: hit.from, to: hit.to, targets } : null;
  });

  const offContribution = registerEditorContribution({
    id: "android.resources",
    extensions: (ctx) => {
      if (ctx.virtual || (ctx.language !== "java" && ctx.language !== "kotlin" && ctx.language !== "xml")) return [];
      const detectHere = (state: EditorState, pos: number) =>
        detectAndroidReference(ctx.language, ctx.path, state.doc.toString(), pos, projectDefaultPackage());
      const definition: ContributedDefinition = async (view, pos) => {
        const hit = detectHere(view.state, pos);
        if (!hit) return false;
        const targets = await resolveHit(hit);
        if (!targets.length) return false;
        await showTargets(view, pos, targets);
        return true;
      };
      definition.canHandle = (state, pos) => detectHere(state, pos) !== null;

      const exts = [
        EditorState.languageData.of((state, pos) =>
          definition.canHandle?.(state, pos) ? [{ [CONTRIBUTED_DEFINITION]: definition }] : [],
        ),
      ];
      if (ctx.language === "xml") {
        exts.push(EditorState.languageData.of(() => [{ openideaCompletion: androidXmlCompletionSource(ctx.path) }]));
        if (ctx.path.includes("/res/")) {
          exts.push(xmlColorSwatches);
        }
      }
      return exts;
    },
  });

  return () => {
    offNav();
    offContribution();
  };
}
