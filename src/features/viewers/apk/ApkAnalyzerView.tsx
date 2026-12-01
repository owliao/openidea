/**
 * Read-only APK / AAB Analyzer editor: inspects ZIP entry size breakdown, DEX 65K method and
 * package counts, decoded AndroidManifest.xml (AXML), and supports comparing against another APK.
 */
import { useEffect, useMemo, useState } from "react";
import clsx from "clsx";
import { call, commands, type ApkAnalysis, type ApkDiff } from "@/platform/ipc";
import { EmptyState, Input, T } from "@/ui";
import type { EditorInput } from "@/workbench/contributions";
import { formatSize } from "../fileKinds";
import styles from "./ApkAnalyzer.module.css";

type ApkTab = "files" | "dex" | "manifest" | "diff";

function formatDelta(delta: number): string {
  if (delta === 0) return "0 B";
  const sign = delta > 0 ? "+" : "-";
  return `${sign}${formatSize(Math.abs(delta))}`;
}

export function ApkAnalyzerView({ input }: { input: EditorInput }) {
  const path = input.path ?? "";
  const [analysis, setAnalysis] = useState<ApkAnalysis | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState<ApkTab>("files");
  const [filter, setFilter] = useState("");
  const [diff, setDiff] = useState<ApkDiff | null>(null);
  const [diffBusy, setDiffBusy] = useState(false);

  useEffect(() => {
    if (!path) return;
    let active = true;
    void call(commands.androidApkInspect(path))
      .then((res) => {
        if (!active) return;
        setAnalysis(res);
        setError(null);
      })
      .catch((e: unknown) => {
        if (!active) return;
        setAnalysis(null);
        setError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      active = false;
    };
  }, [path]);

  const filteredEntries = useMemo(() => {
    if (!analysis) return [];
    const q = filter.trim().toLowerCase();
    const list = q
      ? analysis.entries.filter((e) => e.path.toLowerCase().includes(q) || e.category.toLowerCase().includes(q))
      : analysis.entries;
    return list.slice(0, 500);
  }, [analysis, filter]);

  const totalMethods = useMemo(
    () => (analysis ? analysis.dexFiles.reduce((sum, d) => sum + d.methodCount, 0) : 0),
    [analysis],
  );

  const handleCompare = async () => {
    if (!path) return;
    try {
      const { open } = await import("@/platform/dialog");
      const picked = await open({
        multiple: false,
        directory: false,
        filters: [{ name: "Android Archive", extensions: ["apk", "aab"] }],
      });
      const other = Array.isArray(picked) ? picked[0] : picked;
      if (!other) return;
      setDiffBusy(true);
      const result = await call(commands.androidApkDiff(other, path));
      setDiff(result);
      setTab("diff");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setDiffBusy(false);
    }
  };

  if (error) {
    return (
      <div className={styles.root}>
        <EmptyState title="Could not inspect APK">
          <span>{error}</span>
        </EmptyState>
      </div>
    );
  }

  if (!analysis) {
    return (
      <div className={styles.root}>
        <EmptyState title="Analyzing archive…" />
      </div>
    );
  }

  return (
    <div className={styles.root}>
      <div className={styles.header}>
        <span className={styles.stat}>
          <span className={styles.statLabel}>
            <T>Archive size:</T>
          </span>
          <span className={styles.statVal}>{formatSize(analysis.fileSize)}</span>
        </span>
        <span className={styles.stat}>
          <span className={styles.statLabel}>
            <T>Raw size:</T>
          </span>
          <span className={styles.statVal}>{formatSize(analysis.totalRawSize)}</span>
        </span>
        <span className={styles.stat}>
          <span className={styles.statLabel}>
            <T>Files:</T>
          </span>
          <span className={styles.statVal}>{analysis.entryCount}</span>
        </span>
        {analysis.dexFiles.length > 0 && (
          <span className={styles.stat}>
            <span className={styles.statLabel}>
              <T>DEX methods:</T>
            </span>
            <span className={styles.statVal}>{totalMethods.toLocaleString()}</span>
          </span>
        )}
        {analysis.manifest.packageName && (
          <span className={styles.stat}>
            <span className={styles.statLabel}>
              <T>Package:</T>
            </span>
            <span className={styles.statVal}>{analysis.manifest.packageName}</span>
          </span>
        )}
        {analysis.manifest.minSdk && (
          <span className={styles.stat}>
            <span className={styles.statLabel}>SDK:</span>
            <span className={styles.statVal}>
              {analysis.manifest.minSdk} / {analysis.manifest.targetSdk ?? "?"}
            </span>
          </span>
        )}
        <span className={styles.spacer} />
        <button type="button" className={styles.btn} disabled={diffBusy} onClick={() => void handleCompare()}>
          <T>Compare With APK…</T>
        </button>
      </div>

      <div className={styles.tabs} role="tablist">
        <button
          type="button"
          role="tab"
          aria-selected={tab === "files"}
          className={clsx(styles.tab, tab === "files" && styles.tabActive)}
          onClick={() => setTab("files")}
        >
          <T>Contents</T> ({analysis.entryCount})
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "dex"}
          className={clsx(styles.tab, tab === "dex" && styles.tabActive)}
          onClick={() => setTab("dex")}
        >
          DEX ({analysis.dexFiles.length})
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "manifest"}
          className={clsx(styles.tab, tab === "manifest" && styles.tabActive)}
          onClick={() => setTab("manifest")}
        >
          AndroidManifest.xml
        </button>
        {diff && (
          <button
            type="button"
            role="tab"
            aria-selected={tab === "diff"}
            className={clsx(styles.tab, tab === "diff" && styles.tabActive)}
            onClick={() => setTab("diff")}
          >
            <T>Diff</T> ({formatDelta(diff.sizeDelta)})
          </button>
        )}
        <span className={styles.spacer} />
        {tab === "files" && (
          <Input
            className={styles.filterInput}
            placeholder="Filter archive entries…"
            aria-label="Filter archive entries"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
          />
        )}
      </div>

      {tab === "files" && (
        <>
          <div className={styles.categories}>
            {analysis.categories.map((c) => (
              <span key={c.category} className={styles.catChip}>
                <strong>{c.category}</strong>
                <span className={styles.mono}>{formatSize(c.compressedSize)}</span>
                <span className={styles.muted}>({c.fileCount})</span>
              </span>
            ))}
          </div>
          <div className={styles.scroll}>
            <table className={styles.table}>
              <thead>
                <tr>
                  <th>
                    <T>Path</T>
                  </th>
                  <th>
                    <T>Category</T>
                  </th>
                  <th>
                    <T>Raw Size</T>
                  </th>
                  <th>
                    <T>Download Size</T>
                  </th>
                  <th>%</th>
                </tr>
              </thead>
              <tbody>
                {filteredEntries.map((entry) => {
                  const pct =
                    analysis.totalCompressedSize > 0
                      ? ((entry.compressedSize / analysis.totalCompressedSize) * 100).toFixed(1)
                      : "0.0";
                  return (
                    <tr key={entry.path}>
                      <td className={styles.mono}>{entry.path}</td>
                      <td>{entry.category}</td>
                      <td className={styles.mono}>{formatSize(entry.rawSize)}</td>
                      <td className={styles.mono}>{formatSize(entry.compressedSize)}</td>
                      <td className={clsx(styles.mono, styles.muted)}>{pct}%</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </>
      )}

      {tab === "dex" && (
        <div className={styles.scroll}>
          {analysis.dexFiles.length === 0 ? (
            <EmptyState title="No DEX files found" />
          ) : (
            analysis.dexFiles.map((dex) => (
              <div key={dex.name} className={styles.dexSection}>
                <div className={styles.dexTitle}>
                  <span className={styles.mono}>{dex.name}</span>
                  <span className={styles.muted}>
                    {formatSize(dex.rawSize)} · {dex.classCount} classes · {dex.methodCount.toLocaleString()} / 65,536
                    methods
                  </span>
                </div>
                <table className={styles.table}>
                  <thead>
                    <tr>
                      <th>
                        <T>Package</T>
                      </th>
                      <th>
                        <T>Classes</T>
                      </th>
                      <th>
                        <T>Methods</T>
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {dex.packages.map((pkg) => (
                      <tr key={pkg.name}>
                        <td className={styles.mono}>{pkg.name}</td>
                        <td className={styles.mono}>{pkg.classCount}</td>
                        <td className={styles.mono}>{pkg.methodCount}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ))
          )}
        </div>
      )}

      {tab === "manifest" && (
        <div className={styles.scroll}>
          {analysis.manifest.permissions.length > 0 && (
            <div className={styles.perms}>
              {analysis.manifest.permissions.map((perm) => (
                <span key={perm} className={clsx(styles.catChip, styles.mono)}>
                  {perm}
                </span>
              ))}
            </div>
          )}
          {analysis.manifest.xml ? (
            <pre className={styles.manifestPre}>{analysis.manifest.xml}</pre>
          ) : (
            <EmptyState title="AndroidManifest.xml not decoded">
              <span>
                <T>AAB protobuf manifests require bundletool; APK binary XML manifests are decoded automatically.</T>
              </span>
            </EmptyState>
          )}
        </div>
      )}

      {tab === "diff" && diff && (
        <div className={styles.scroll}>
          <table className={styles.table}>
            <thead>
              <tr>
                <th>
                  <T>Path</T>
                </th>
                <th>
                  <T>Status</T>
                </th>
                <th>
                  <T>Old Size</T>
                </th>
                <th>
                  <T>New Size</T>
                </th>
                <th>
                  <T>Delta</T>
                </th>
              </tr>
            </thead>
            <tbody>
              {diff.entries.map((item) => (
                <tr key={item.path}>
                  <td className={styles.mono}>{item.path}</td>
                  <td>{item.status}</td>
                  <td className={styles.mono}>{formatSize(item.oldSize)}</td>
                  <td className={styles.mono}>{formatSize(item.newSize)}</td>
                  <td className={clsx(styles.mono, item.delta > 0 ? styles.removed : styles.added)}>
                    {formatDelta(item.delta)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
