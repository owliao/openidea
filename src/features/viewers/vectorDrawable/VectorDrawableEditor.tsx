/**
 * Android VectorDrawable XML live preview wrapper: renders `<vector>` drawables beside the XML
 * editor using OpenIDEA's ImageViewer (zoom, fit, chessboard background), while non-`<vector>`
 * drawables (`<selector>`, `<shape>`) stay in plain editor mode.
 */
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import clsx from "clsx";
import { editorsFor } from "@/editor/api";
import { tx } from "@/platform/i18n";
import { call, commands, isTauri } from "@/platform/ipc";
import { EmptyState, FloatingToolbar, SplitGroup, SplitHandle, SplitPanel } from "@/ui";
import { imageInput } from "../fileKinds";
import { ImageViewer } from "../ImageViewer";
import { LayoutActions } from "../LayoutActions";
import { createLayoutModes, modeOf } from "../layoutModes";
import { vectorDrawableToSvg } from "./convert";
import { useLiveVectorDrawable } from "./live";
import styles from "../markdown/Markdown.module.css";

export const vectorDrawableModes = createLayoutModes("openidea.vectorDrawable.defaultMode");

const SPLIT_STORAGE_KEY = "openidea.vectorDrawable.split";
const DEFAULT_SPLIT_LAYOUT = { editor: 50, preview: 50 };

export function VectorDrawableLayoutActions({ tabId }: { path: string; tabId: string }) {
  const mode = vectorDrawableModes.useModes((s) => modeOf(s, tabId));
  return <LayoutActions tabId={tabId} mode={mode} label={tx("VectorDrawable editor layout")} />;
}

function VectorDrawablePreview({ path }: { path: string }) {
  const liveText = useLiveVectorDrawable((s) => s[path]) ?? null;
  const [diskText, setDiskText] = useState<string | null>(null);
  const [colorMap, setColorMap] = useState<Record<string, string>>({});

  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    void call(commands.fsReadText(path))
      .then((text) => {
        if (active) setDiskText(text);
      })
      .catch(() => {});
    void call(commands.androidResources())
      .then((entries) => {
        if (!active) return;
        const map: Record<string, string> = {};
        for (const e of entries) {
          if (e.resType === "color" && e.value && !map[e.name]) {
            map[e.name] = e.value;
          }
        }
        setColorMap(map);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [path]);

  const xml = liveText ?? diskText ?? "";
  const svg = useMemo(() => vectorDrawableToSvg(xml, colorMap), [xml, colorMap]);

  if (!svg) {
    return (
      <EmptyState title="Not a VectorDrawable">
        <span>{tx("Live preview is available for <vector> XML drawables.")}</span>
      </EmptyState>
    );
  }
  return <ImageViewer input={imageInput(`${path}.svg`)} source={svg} />;
}

export function VectorDrawableEditor({
  path,
  tabId,
  children,
  actionsInTabs = false,
}: {
  path: string;
  tabId: string;
  children: ReactNode;
  actionsInTabs?: boolean;
}) {
  const mode = vectorDrawableModes.useModes((s) => modeOf(s, tabId));
  useEffect(() => vectorDrawableModes.pin(tabId), [tabId]);
  const ref = useRef<HTMLDivElement>(null);
  const editorRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const el = editorRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    let width = el.clientWidth;
    const ro = new ResizeObserver(() => {
      const next = el.clientWidth;
      if (next === width) return;
      width = next;
      if (next <= 0) return;
      for (const ed of editorsFor(path)) {
        if (!ed.tabId || ed.tabId === tabId) ed.view.requestMeasure();
      }
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, [path, tabId]);

  const splitBounds = mode === "split" ? { minSize: "10%", maxSize: "90%" } : {};
  return (
    <div ref={ref} className={clsx(styles.split, styles[`mode-${mode}`])}>
      <SplitGroup
        orientation="horizontal"
        className={styles.group}
        storageKey={mode === "split" ? SPLIT_STORAGE_KEY : undefined}
        defaultLayout={mode === "split" ? DEFAULT_SPLIT_LAYOUT : undefined}
      >
        <SplitPanel id="editor" style={{ overflow: "hidden" }} disabled={mode === "preview"} {...splitBounds}>
          <div ref={editorRef} className={styles.editor}>
            {children}
          </div>
        </SplitPanel>
        {mode === "split" && <SplitHandle aria-label={tx("Resize VectorDrawable preview")} />}
        {mode !== "editor" && (
          <SplitPanel id="preview" style={{ overflow: "hidden", display: "flex" }} {...splitBounds}>
            <VectorDrawablePreview path={path} />
          </SplitPanel>
        )}
      </SplitGroup>
      {!actionsInTabs && (
        <FloatingToolbar targetRef={ref}>
          <VectorDrawableLayoutActions path={path} tabId={tabId} />
        </FloatingToolbar>
      )}
    </div>
  );
}
