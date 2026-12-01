/**
 * Logcat tool window: the device picker, the level and text filters (including `package:mine`),
 * filter presets, clickable JVM/Kotlin stack traces, soft wrap, log export, and the streaming
 * virtualised log below them.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import clsx from "clsx";
import { useVirtualizer } from "@tanstack/react-virtual";
import { Channel } from "@tauri-apps/api/core";
import { toBase64 } from "@/platform/base64";
import { useBuildModel } from "@/platform/buildModel";
import { call, commands, isCancelled, nextRequestId } from "@/platform/ipc";
import type { LogcatLevel, LogcatLine } from "@/platform/ipc";
import { useTx } from "@/platform/i18n";
import { Input, IconButton, Select, T, EmptyState, showContextMenu, type MenuItem } from "@/ui";
import { androidModulesOf } from "@/workbench/androidVariants";
import { notifications } from "@/workbench/contributions";
import { promptInput } from "@/workbench/inputDialogs";
import { FILTER_LEVELS, LEVEL_CLASS, filterLines, formatExportLines, shortTime } from "./model";
import { compileQuery } from "./query";
import { forgetFilters, rememberFilter } from "./history";
import { removePreset, savePreset } from "./presets";
import { openStackFrame, splitStackMessage } from "./stacktrace";
import {
  IOS_PREFIX,
  appendLines,
  clearLines,
  setDevices,
  setDevicesError,
  setPaused,
  setProcessNames,
  setStatus,
  simulatorUdid,
  useLogcat,
  type LogcatRow,
} from "./store";
import styles from "./Logcat.module.css";

/** Rows are measured: a wrapped message makes its row taller. */
const ROW_HEIGHT = 22;
/** Interval between `adb shell ps` process-map refreshes for active Android streams. */
const PROCESS_MAP_POLL_MS = 5_000;

const LEVEL_LABELS: Record<LogcatLevel, string> = {
  verbose: "Verbose",
  debug: "Debug",
  info: "Info",
  warn: "Warnings",
  error: "Errors",
  fatal: "Fatal",
  unknown: "Unknown",
};

/** The device whose log the buffer holds: reopening the window keeps it, switching
 * devices starts clean. */
let bufferedFor: string | null = null;

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function quoteIfNeeded(value: string): string {
  return /[\s|&()"]/.test(value) ? `"${value.replace(/"/g, "")}"` : value;
}

function appendQueryTerm(current: string, term: string): string {
  const base = current.trim();
  if (!base) return term;
  if (base.includes(term)) return base;
  return `${base} ${term}`;
}

function LogMessage({ text }: { text: string }) {
  const segments = splitStackMessage(text);
  if (segments.length === 1 && segments[0]!.kind === "text") {
    return <span className={styles.message}>{text}</span>;
  }
  return (
    <span className={styles.message}>
      {segments.map((seg) =>
        seg.kind === "text" ? (
          <span key={seg.offset}>{seg.text}</span>
        ) : (
          <button
            key={seg.offset}
            type="button"
            className={styles.stackLink}
            onClick={(e) => {
              e.stopPropagation();
              void openStackFrame(seg);
            }}
          >
            {seg.text}
          </button>
        ),
      )}
    </span>
  );
}

export function LogcatView() {
  const tx = useTx();
  const buildModel = useBuildModel((s) => s.model);
  const devices = useLogcat((s) => s.devices);
  const simulators = useLogcat((s) => s.simulators);
  const devicesError = useLogcat((s) => s.devicesError);
  const loadingDevices = useLogcat((s) => s.loadingDevices);
  const serial = useLogcat((s) => s.serial);
  const level = useLogcat((s) => s.level);
  const query = useLogcat((s) => s.query);
  const history = useLogcat((s) => s.history);
  const presets = useLogcat((s) => s.presets);
  const processNames = useLogcat((s) => s.processNames);
  const softWrap = useLogcat((s) => s.softWrap);
  const paused = useLogcat((s) => s.paused);
  const follow = useLogcat((s) => s.follow);
  const status = useLogcat((s) => s.status);
  const error = useLogcat((s) => s.error);
  const lines = useLogcat((s) => s.lines);

  const [streamEpoch, setStreamEpoch] = useState(0);
  const clearDeviceNext = useRef(false);

  const minePackages = useMemo(() => {
    const packages = new Set<string>();
    for (const mod of androidModulesOf(buildModel)) {
      if (mod.info.applicationId) packages.add(mod.info.applicationId);
      if (mod.info.namespace) packages.add(mod.info.namespace);
      for (const variant of mod.info.variants ?? []) {
        if (variant.applicationId) packages.add(variant.applicationId);
      }
    }
    return [...packages];
  }, [buildModel]);

  const refreshProcessMap = useCallback((targetSerial: string | null) => {
    if (!targetSerial || simulatorUdid(targetSerial) !== null) {
      setProcessNames({});
      return;
    }
    void call(commands.androidProcessMap(targetSerial))
      .then((map) => {
        if (useLogcat.getState().serial !== targetSerial) return;
        if (map && typeof map === "object") {
          setProcessNames(map as Record<number, string>);
        }
      })
      .catch(() => {});
  }, []);

  const refreshDevices = useCallback(() => {
    useLogcat.setState({ loadingDevices: true });
    // adb missing is only an error when there are no simulators to show instead.
    void Promise.all([
      call(commands.androidDevices()).then(
        (list) => ({ list, error: null }),
        (e: unknown) => ({ list: [], error: message(e) }),
      ),
      call(commands.iosBootedSimulators()).catch(() => []),
    ]).then(([android, simulators]) => {
      if (android.error && !simulators.length) setDevicesError(android.error);
      else {
        setDevices(android.list, simulators);
        refreshProcessMap(useLogcat.getState().serial);
      }
    });
  }, [refreshProcessMap]);

  useEffect(() => {
    refreshDevices();
  }, [refreshDevices]);

  const scrollRef = useRef<HTMLDivElement>(null);
  /** The scrollTop we last wrote: only the user can move the view above it. */
  const written = useRef(0);
  /** Where ↑/↓ are in the history; `null` while the box holds freshly typed text. */
  const browse = useRef<{ index: number; draft: string } | null>(null);

  /** ↑ walks back in time, ↓ returns to what was typed (−1 is that draft). */
  const recall = (step: 1 | -1) => {
    if (!history.length) return;
    if (!browse.current) browse.current = { index: -1, draft: query };
    const index = Math.max(-1, Math.min(browse.current.index + step, history.length - 1));
    if (index === browse.current.index) return;
    browse.current.index = index;
    useLogcat.setState({ query: index < 0 ? browse.current.draft : history[index]! });
  };

  const applyFilter = (value: string, nextLevel?: LogcatLevel) => {
    browse.current = null;
    useLogcat.setState({
      query: value,
      ...(nextLevel ? { level: nextLevel } : {}),
      history: rememberFilter(value),
    });
  };

  const clearDeviceBuffer = () => {
    if (!serial || simulatorUdid(serial) !== null) return;
    clearLines();
    clearDeviceNext.current = true;
    setStreamEpoch((n) => n + 1);
  };

  const handleSavePreset = async () => {
    const name = await promptInput({
      title: "Save Filter Preset",
      label: "Preset name:",
      placeholder: "e.g. My App Errors",
    });
    if (!name) return;
    useLogcat.setState({ presets: savePreset({ name, query, level }) });
  };

  const historyItems = (): MenuItem[] => [
    ...history.map((entry) => ({ label: entry, verbatim: true, run: () => applyFilter(entry) })),
    { kind: "separator" as const },
    { label: "Clear History", run: () => useLogcat.setState({ history: forgetFilters() }) },
  ];

  const presetItems = (): MenuItem[] => {
    const items: MenuItem[] = [];
    if (minePackages.length > 0) {
      items.push({
        label: "My App (package:mine)",
        run: () => applyFilter("package:mine"),
      });
    }
    items.push({
      label: "Errors Only",
      run: () => {
        browse.current = null;
        useLogcat.setState({ level: "error" });
      },
    });
    if (presets.length > 0) {
      items.push({ kind: "separator" as const });
      for (const preset of presets) {
        items.push({
          label: preset.name,
          verbatim: true,
          run: () => applyFilter(preset.query, preset.level),
        });
      }
    }
    items.push({ kind: "separator" as const });
    items.push({
      label: "Save Current Filter as Preset…",
      disabled: !query.trim() && level === "verbose",
      run: () => void handleSavePreset(),
    });
    if (presets.length > 0) {
      items.push({
        label: "Delete Preset",
        submenu: presets.map((preset) => ({
          label: preset.name,
          verbatim: true,
          danger: true,
          run: () => useLogcat.setState({ presets: removePreset(preset.name) }),
        })),
      });
    }
    return items;
  };

  // One stream per device: switching devices (or closing the window) cancels it.
  useEffect(() => {
    if (!serial) {
      setStatus("idle");
      return;
    }
    if (bufferedFor !== serial) {
      clearLines();
      bufferedFor = serial;
      written.current = 0;
    }
    const shouldClearDevice = clearDeviceNext.current;
    clearDeviceNext.current = false;

    const request = nextRequestId();
    let active = true;
    const isCurrent = () => active && useLogcat.getState().serial === serial;
    const channel = new Channel<LogcatLine[]>((batch) => {
      if (isCurrent()) appendLines(batch);
    });
    setStatus("running");
    const udid = simulatorUdid(serial);
    call(
      udid !== null
        ? commands.iosSimulatorLog(request, udid, channel)
        : commands.androidLogcat(request, serial, shouldClearDevice, channel),
    )
      .then(() => {
        if (!isCurrent()) return;
        setStatus("idle");
        // A simulator's stream ends when it shuts down: drop it from the picker.
        if (udid !== null) refreshDevices();
      })
      .catch((e) => {
        if (!isCurrent()) return;
        if (isCancelled(e)) setStatus("idle");
        else setStatus("error", message(e));
      });
    return () => {
      active = false;
      void commands.cancelRequest(request);
    };
  }, [serial, streamEpoch, refreshDevices]);

  // Keep PID -> package names fresh for active Android devices so `package:mine` stays accurate.
  useEffect(() => {
    if (!serial || simulatorUdid(serial) !== null) {
      setProcessNames({});
      return;
    }
    refreshProcessMap(serial);
    const timer = window.setInterval(() => refreshProcessMap(serial), PROCESS_MAP_POLL_MS);
    return () => window.clearInterval(timer);
  }, [serial, refreshProcessMap]);

  const queryContext = useMemo(() => ({ processNames, minePackages }), [processNames, minePackages]);
  const rows = useMemo(() => filterLines(lines, level, query, queryContext), [lines, level, query, queryContext]);
  const filterError = useMemo(() => compileQuery(query).error, [query]);
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_HEIGHT,
    // Rows are identified by their line, not by position: the buffer drops old lines.
    getItemKey: (index) => rows[index]!.id,
    overscan: 16,
  });

  useEffect(() => {
    virtualizer.measure();
  }, [softWrap, virtualizer]);

  const handleExportLog = async () => {
    if (!rows.length) return;
    try {
      const { save } = await import("@/platform/dialog");
      const safeSerial = (serial ?? "device").replace(/[^A-Za-z0-9_.-]+/g, "_");
      const chosen = await save({
        defaultPath: `logcat-${safeSerial}.log`,
        filters: [{ name: "Log", extensions: ["log", "txt"] }],
      });
      if (!chosen) return;
      const existing = await call(commands.fsEntryKind(chosen)).catch(() => null);
      if (existing === "file") {
        await call(commands.fsDelete(chosen));
      }
      const content = formatExportLines(rows, processNames);
      await call(commands.fsCreateFileBytes(chosen, toBase64(new TextEncoder().encode(content))));
      notifications().notify({
        group: "logcat",
        level: "info",
        title: "Log exported",
        body: chosen,
        key: "logcat-export",
      });
    } catch (e) {
      notifications().notify({
        group: "logcat",
        level: "error",
        title: "Could not export log",
        body: message(e),
        key: "logcat-export",
      });
    }
  };

  const rowMenuItems = (line: LogcatRow): MenuItem[] => {
    const items: MenuItem[] = [];
    const pkg = processNames[line.pid];
    if (line.tag) {
      const tag = line.tag;
      items.push(
        {
          label: tx`Filter by tag "${tag}"`,
          run: () => applyFilter(appendQueryTerm(query, `tag:${quoteIfNeeded(tag)}`)),
        },
        {
          label: tx`Exclude tag "${tag}"`,
          run: () => applyFilter(appendQueryTerm(query, `-tag:${quoteIfNeeded(tag)}`)),
        },
      );
    }
    if (pkg) {
      items.push({
        label: tx`Filter by package "${pkg}"`,
        run: () => applyFilter(appendQueryTerm(query, `package:${quoteIfNeeded(pkg)}`)),
      });
    }
    if (items.length > 0) items.push({ kind: "separator" as const });
    items.push({
      label: "Copy Message",
      run: () => void navigator.clipboard?.writeText(line.message),
    });
    items.push({ kind: "separator" as const });
    items.push({ label: "Clear", run: clearLines });
    if (serial && simulatorUdid(serial) === null) {
      items.push({ label: "Clear Device Buffer", run: clearDeviceBuffer });
    }
    items.push({
      label: "Export Log…",
      disabled: !rows.length,
      run: () => void handleExportLog(),
    });
    return items;
  };

  // Follow the tail: `totalSize` changes only after the rows below have been
  // measured, so waiting on it as well is what lands us on the real last line
  // when a burst arrives (React commits, the virtualiser measures, this runs again).
  const totalSize = virtualizer.getTotalSize();
  useLayoutEffect(() => {
    if (!follow) return;
    const el = scrollRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    written.current = el.scrollTop;
  }, [rows, follow, totalSize]);

  const deviceOptions = devices.map((d) => ({
    value: d.serial,
    verbatim: true,
    label: d.model ? `${d.model} (${d.serial})` : d.serial,
    detail: d.state === "device" ? undefined : d.state,
    disabled: d.state !== "device",
  }));
  for (const sim of simulators) {
    deviceOptions.push({
      value: IOS_PREFIX + sim.udid,
      verbatim: true,
      label: tx`${sim.name} (${sim.runtime} Simulator)`,
      // Simulators often share a name ("iPhone 18 Pro Max" twice): the UDID tells them apart.
      detail: sim.udid.slice(0, 8),
      disabled: false,
    });
  }

  return (
    <div className={styles.view}>
      <div className={styles.toolbar}>
        <Select
          className={styles.device}
          aria-label={"Device"}
          placeholder="No devices"
          value={serial}
          options={deviceOptions}
          onChange={(value) => useLogcat.setState({ serial: value })}
        />
        <Select
          className={styles.level}
          aria-label={"Minimum level"}
          value={level}
          options={FILTER_LEVELS.map((value) => ({ value, label: LEVEL_LABELS[value] }))}
          onChange={(value) => useLogcat.setState({ level: value })}
        />
        <Input
          className={styles.search}
          placeholder="Filter, e.g. package:mine tag:glide -message:bitmap level:error"
          aria-label={"Filter log lines"}
          title={
            "package:mine · package: · tag: · message: · pid: · level: · -term · a|b · (a|b) -c · message~:regex · ↑ for history"
          }
          invalid={filterError !== null}
          value={query}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              useLogcat.setState({ history: rememberFilter(query) });
              browse.current = null;
            } else if (e.key === "ArrowUp" || e.key === "ArrowDown") {
              e.preventDefault();
              recall(e.key === "ArrowUp" ? 1 : -1);
            }
          }}
          onChange={(e) => {
            browse.current = null;
            useLogcat.setState({ query: e.target.value });
          }}
        />
        <IconButton
          icon="bookmark"
          title="Filter presets"
          size="small"
          onClick={(e) => showContextMenu({ clientX: e.clientX, clientY: e.clientY }, presetItems())}
        />
        <IconButton
          icon="history"
          title="Filter history"
          size="small"
          disabled={!history.length}
          onClick={(e) => showContextMenu({ clientX: e.clientX, clientY: e.clientY }, historyItems())}
        />
        <IconButton
          icon="soft-wrap"
          title="Soft-Wrap"
          size="small"
          pressed={softWrap}
          onClick={() => useLogcat.setState({ softWrap: !softWrap })}
        />
        <IconButton
          icon={paused ? "resume" : "pause"}
          title={paused ? "Resume" : "Pause"}
          size="small"
          pressed={paused}
          onClick={() => setPaused(!paused)}
        />
        <IconButton
          icon="arrow-down"
          title={follow ? "Following the end (click to stop)" : "Scroll to end"}
          size="small"
          pressed={follow}
          onClick={() => useLogcat.setState({ follow: !follow })}
        />
        <IconButton
          icon="export"
          title="Export log"
          size="small"
          disabled={!rows.length}
          onClick={() => void handleExportLog()}
        />
        <IconButton icon="trash" title="Clear" size="small" onClick={clearLines} />
        <IconButton
          icon="refresh"
          title="Refresh devices"
          size="small"
          disabled={loadingDevices}
          onClick={refreshDevices}
        />
      </div>

      {devicesError ? (
        <EmptyState title="No Android devices">
          <span>{devicesError}</span>
        </EmptyState>
      ) : !devices.length && !simulators.length ? (
        <EmptyState title={loadingDevices ? "Looking for devices…" : "No Android devices"}>
          <span>
            <T>Connect a device over USB, or start an emulator. Logcat uses the Android SDK's adb.</T>
          </span>
        </EmptyState>
      ) : (
        <div
          ref={scrollRef}
          className={styles.log}
          role="log"
          aria-label={"Device log"}
          tabIndex={0}
          onScroll={(e) => {
            const el = e.currentTarget;
            // Our own writes always end at the bottom, so a move upwards is the user's:
            // scrolling up stops following, and only the toolbar arrow resumes it.
            const up = el.scrollTop < written.current - 4;
            written.current = el.scrollTop;
            if (up && follow) useLogcat.setState({ follow: false });
          }}
        >
          <div className={styles.canvas} style={{ height: virtualizer.getTotalSize() }}>
            {virtualizer.getVirtualItems().map((item) => {
              const line = rows[item.index]!;
              const pkg = processNames[line.pid];
              return (
                <div
                  key={item.key}
                  ref={virtualizer.measureElement}
                  data-index={item.index}
                  className={clsx(styles.row, !softWrap && styles.rowNoWrap, styles[LEVEL_CLASS[line.level]])}
                  style={{ transform: `translateY(${item.start}px)` }}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    showContextMenu({ clientX: e.clientX, clientY: e.clientY }, rowMenuItems(line));
                  }}
                >
                  <span className={styles.time}>{shortTime(line.time)}</span>
                  <span className={styles.pid} title={pkg}>
                    {line.pid || ""}
                  </span>
                  <span className={styles.tag}>{line.tag}</span>
                  <LogMessage text={line.message} />
                </div>
              );
            })}
          </div>
          {!rows.length && (
            <div className={styles.empty}>
              {lines.length ? <T>No lines match the filter</T> : <T>Waiting for output…</T>}
            </div>
          )}
        </div>
      )}

      <div className={styles.status}>
        <span>{status === "running" ? <T>Streaming</T> : status === "error" ? <T>Stopped</T> : <T>Idle</T>}</span>
        {paused && <span className={styles.warn}>Paused</span>}
        {filterError && <span className={styles.error}>Filter ignored: {filterError}</span>}
        <span className={styles.count}>
          {rows.length === lines.length ? lines.length : `${rows.length} / ${lines.length}`}
        </span>
        {error && <span className={styles.error}>{error}</span>}
      </div>
    </div>
  );
}
