/**
 * Build Variants tool window (Android Studio's left-stripe panel): lists every Android Gradle
 * module in the open project and lets the developer switch its active build variant.
 */
import { useMemo } from "react";
import { executeAction } from "@/platform/actions";
import { useBuildModel } from "@/platform/buildModel";
import { useTx } from "@/platform/i18n";
import type { AndroidModuleKind } from "@/platform/ipc";
import { EmptyState, IconButton, Select, T, type SelectOption } from "@/ui";
import {
  activeAndroidVariant,
  androidModulesOf,
  resetAndroidVariants,
  selectAndroidVariant,
  useAndroidVariants,
} from "@/workbench/androidVariants";
import styles from "./BuildVariants.module.css";

function moduleKindLabel(kind: AndroidModuleKind): string {
  switch (kind) {
    case "application":
      return "Application";
    case "library":
      return "Library";
    case "dynamicFeature":
      return "Dynamic Feature";
    case "test":
      return "Test";
  }
}

export function BuildVariantsView() {
  const tx = useTx();
  const model = useBuildModel((s) => s.model);
  const selected = useAndroidVariants((s) => s.selected);
  const modules = useMemo(() => androidModulesOf(model), [model]);
  const hasOverrides = Object.keys(selected).length > 0;

  if (!modules.length) {
    return (
      <div className={styles.root}>
        <EmptyState title="No Android modules found">
          <T>Open an Android Gradle project or reload Gradle to detect build variants.</T>
        </EmptyState>
      </div>
    );
  }

  return (
    <div className={styles.root}>
      <div className={styles.toolbar}>
        <IconButton icon="refresh" title="Reload Gradle Projects" onClick={() => void executeAction("gradle.reload")} />
        <IconButton
          icon="revert"
          title="Reset Build Variants to Default"
          disabled={!hasOverrides}
          onClick={() => resetAndroidVariants()}
        />
        <span className={styles.spacer} />
      </div>
      <div className={styles.scroll}>
        <table className={styles.table}>
          <thead>
            <tr>
              <th>
                <T>Module</T>
              </th>
              <th>
                <T>Active Build Variant</T>
              </th>
            </tr>
          </thead>
          <tbody>
            {modules.map((entry) => {
              const active = activeAndroidVariant(entry, selected);
              const options: SelectOption[] = (entry.info.variants ?? []).map((v) => ({
                value: v.name,
                label: v.name,
                verbatim: true,
              }));
              const idText = active?.applicationId ?? entry.info.applicationId ?? entry.info.namespace;
              const sdkParts = [
                entry.info.compileSdk,
                entry.info.minSdk !== undefined ? `min ${entry.info.minSdk}` : null,
              ].filter(Boolean);
              const meta = [idText, ...sdkParts].filter(Boolean).join(" · ");
              return (
                <tr key={entry.key}>
                  <td>
                    <div className={styles.moduleCell}>
                      <div className={styles.moduleHeader}>
                        <span className={styles.modulePath}>{entry.path}</span>
                        <span className={styles.kindBadge}>
                          <T>{moduleKindLabel(entry.info.kind)}</T>
                        </span>
                      </div>
                      {meta && <span className={styles.meta}>{meta}</span>}
                    </div>
                  </td>
                  <td className={styles.variantCell}>
                    <Select
                      value={active?.name ?? ""}
                      options={options}
                      onChange={(name) => selectAndroidVariant(entry.key, name)}
                      aria-label={tx`Select build variant for ${entry.path}`}
                    />
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}
