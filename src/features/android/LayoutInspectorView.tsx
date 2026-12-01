/**
 * Lightweight Android Layout Inspector tool window: captures device screenshot + `uiautomator`
 * UI tree, supports click-to-select hit testing on the screenshot, highlights the selected view
 * bounds, inspects node attributes, and jumps directly to `@+id/` XML definitions in the project.
 */
import { useEffect, useMemo, useState, type MouseEvent } from "react";
import clsx from "clsx";
import { call, commands, isTauri, type AndroidUiNode, type AndroidUiSnapshot } from "@/platform/ipc";
import { EmptyState, IconButton, Select, T } from "@/ui";
import { deviceLabel, refreshAndroidDevices, useAndroidDevices } from "@/workbench/androidDevices";
import { editorService, notifications } from "@/workbench/contributions";
import styles from "./LayoutInspector.module.css";

interface FlatNode {
  node: AndroidUiNode;
  depth: number;
}

function flattenTree(root: AndroidUiNode | null): FlatNode[] {
  if (!root) return [];
  const out: FlatNode[] = [];
  const walk = (node: AndroidUiNode, depth: number) => {
    out.push({ node, depth });
    for (const child of node.children) walk(child, depth + 1);
  };
  walk(root, 0);
  return out;
}

function shortClass(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot >= 0 ? name.slice(dot + 1) : name || "View";
}

function shortId(resourceId: string): string {
  const slash = resourceId.lastIndexOf("/");
  return slash >= 0 ? resourceId.slice(slash + 1) : resourceId;
}

/** Finds the smallest-area UI node whose bounds contain `(x, y)` in device pixels. */
export function hitTestUiNode(nodes: readonly FlatNode[], x: number, y: number): AndroidUiNode | null {
  let best: AndroidUiNode | null = null;
  let bestArea = Number.POSITIVE_INFINITY;
  for (const { node } of nodes) {
    const [l, t, r, b] = node.bounds;
    if (r <= l || b <= t) continue;
    if (x >= l && x <= r && y >= t && y <= b) {
      const area = (r - l) * (b - t);
      if (area <= bestArea) {
        bestArea = area;
        best = node;
      }
    }
  }
  return best;
}

export function LayoutInspectorView() {
  const devices = useAndroidDevices((s) => s.devices);
  const onlineDevices = useMemo(() => devices.filter((d) => d.state === "device"), [devices]);
  const [serial, setSerial] = useState<string | null>(null);
  const [snapshot, setSnapshot] = useState<AndroidUiSnapshot | null>(null);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const activeSerial = useMemo(() => {
    if (serial && onlineDevices.some((d) => d.serial === serial)) return serial;
    return onlineDevices[0]?.serial ?? null;
  }, [serial, onlineDevices]);

  useEffect(() => {
    void refreshAndroidDevices();
  }, []);

  const flatNodes = useMemo(() => flattenTree(snapshot?.root ?? null), [snapshot]);
  const selectedNode = useMemo(
    () => flatNodes.find((item) => item.node.id === selectedId)?.node ?? null,
    [flatNodes, selectedId],
  );

  const capture = async () => {
    if (!activeSerial || !isTauri()) return;
    setBusy(true);
    setError(null);
    try {
      const next = await call(commands.androidUiSnapshot(activeSerial));
      setSnapshot(next);
      setSelectedId(next.root?.id ?? null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleCanvasClick = (e: MouseEvent<SVGSVGElement>) => {
    if (!snapshot) return;
    const rect = e.currentTarget.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const x = ((e.clientX - rect.left) / rect.width) * snapshot.width;
    const y = ((e.clientY - rect.top) / rect.height) * snapshot.height;
    const hit = hitTestUiNode(flatNodes, x, y);
    if (hit) setSelectedId(hit.id);
  };

  const jumpToResourceId = async (resourceId: string) => {
    const idName = shortId(resourceId);
    if (!idName) return;
    try {
      const hits = await call(commands.androidResolveResource("id", idName));
      const first = hits[0];
      if (!first) {
        notifications().notify({
          group: "android",
          level: "info",
          title: "Resource ID not found in project",
          body: idName,
        });
        return;
      }
      await editorService().openFile(first.path, {
        selection: { line: first.line, col: first.col },
        focus: true,
      });
    } catch (e) {
      notifications().notify({
        group: "android",
        level: "error",
        title: "Could not open resource declaration",
        body: e instanceof Error ? e.message : String(e),
      });
    }
  };

  return (
    <div className={styles.root}>
      <div className={styles.toolbar}>
        <Select
          className={styles.deviceSelect}
          aria-label="Device"
          placeholder="No devices"
          value={activeSerial}
          options={onlineDevices.map((d) => ({ value: d.serial, verbatim: true, label: deviceLabel(d) }))}
          onChange={(val) => setSerial(val)}
        />
        <button type="button" className={styles.btn} disabled={!activeSerial || busy} onClick={() => void capture()}>
          {busy ? <T>Capturing…</T> : <T>Capture</T>}
        </button>
        <IconButton icon="refresh" title="Refresh devices" size="small" onClick={() => void refreshAndroidDevices()} />
      </div>

      {error ? (
        <EmptyState title="Layout capture failed">
          <span>{error}</span>
        </EmptyState>
      ) : !snapshot ? (
        <EmptyState title="Layout Inspector">
          <span>
            <T>Click Capture to take a screenshot and inspect the live Android View / Compose hierarchy.</T>
          </span>
        </EmptyState>
      ) : (
        <div className={styles.body}>
          <div className={styles.canvasWrap}>
            <div className={styles.screenStage}>
              <img
                className={styles.screenImg}
                src={`data:image/png;base64,${snapshot.screenshotBase64}`}
                alt={snapshot.serial}
              />
              <svg
                className={styles.overlay}
                viewBox={`0 0 ${snapshot.width} ${snapshot.height}`}
                preserveAspectRatio="none"
                onClick={handleCanvasClick}
              >
                {selectedNode && (
                  <rect
                    x={selectedNode.bounds[0]}
                    y={selectedNode.bounds[1]}
                    width={Math.max(0, selectedNode.bounds[2] - selectedNode.bounds[0])}
                    height={Math.max(0, selectedNode.bounds[3] - selectedNode.bounds[1])}
                    fill="none"
                    stroke="var(--accent)"
                    strokeWidth={Math.max(4, Math.round(snapshot.width / 180))}
                  />
                )}
              </svg>
            </div>
          </div>

          <div className={styles.treeWrap}>
            {flatNodes.map(({ node, depth }) => (
              <div
                key={node.id}
                className={clsx(styles.treeRow, node.id === selectedId && styles.treeRowSelected)}
                style={{ paddingLeft: 8 + depth * 12 }}
                onClick={() => setSelectedId(node.id)}
              >
                <span>{shortClass(node.className)}</span>
                {node.resourceId && <span className={styles.resId}>#{shortId(node.resourceId)}</span>}
                {node.text && <span className={styles.nodeText}>&ldquo;{node.text}&rdquo;</span>}
              </div>
            ))}
          </div>

          {selectedNode && (
            <div className={styles.attrs}>
              <div className={styles.attrGrid}>
                <span className={styles.attrKey}>
                  <T>Class</T>
                </span>
                <span className={styles.attrVal}>{selectedNode.className}</span>

                {selectedNode.resourceId && (
                  <>
                    <span className={styles.attrKey}>
                      <T>ID</T>
                    </span>
                    <button
                      type="button"
                      className={styles.linkBtn}
                      onClick={() => void jumpToResourceId(selectedNode.resourceId)}
                    >
                      {selectedNode.resourceId}
                    </button>
                  </>
                )}

                {selectedNode.text && (
                  <>
                    <span className={styles.attrKey}>
                      <T>Text</T>
                    </span>
                    <span className={styles.attrVal}>{selectedNode.text}</span>
                  </>
                )}

                {selectedNode.contentDesc && (
                  <>
                    <span className={styles.attrKey}>
                      <T>Content desc</T>
                    </span>
                    <span className={styles.attrVal}>{selectedNode.contentDesc}</span>
                  </>
                )}

                <span className={styles.attrKey}>
                  <T>Bounds</T>
                </span>
                <span className={styles.attrVal}>
                  [{selectedNode.bounds[0]}, {selectedNode.bounds[1]}] – [{selectedNode.bounds[2]},{" "}
                  {selectedNode.bounds[3]}] ({selectedNode.bounds[2] - selectedNode.bounds[0]} ×{" "}
                  {selectedNode.bounds[3] - selectedNode.bounds[1]} px)
                </span>

                <span className={styles.attrKey}>
                  <T>Flags</T>
                </span>
                <span className={styles.attrVal}>
                  {[
                    selectedNode.clickable ? "clickable" : null,
                    selectedNode.enabled ? "enabled" : "disabled",
                    selectedNode.focused ? "focused" : null,
                  ]
                    .filter(Boolean)
                    .join(", ")}
                </span>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
