/**
 * Dismissible workbench banner shown for trusted Android projects whose generated sources
 * (`R`, BuildConfig, ViewBinding) have not been built yet, with a one-click Generate Sources CTA.
 */
import { useEffect, useState } from "react";
import { useBuildModel } from "@/platform/buildModel";
import { call, commands } from "@/platform/ipc";
import { useProject } from "@/platform/project";
import { Button, Icon, IconButton, T } from "@/ui";
import { androidModulesOf } from "@/workbench/androidVariants";
import { generateAndroidSources } from "./mergedManifest";
import styles from "./AndroidSourcesBanner.module.css";

export function AndroidSourcesBanner() {
  const project = useProject((s) => s.project);
  const model = useBuildModel((s) => s.model);
  const [missingRoot, setMissingRoot] = useState<string | null>(null);
  const [dismissedRoot, setDismissedRoot] = useState<string | null>(null);
  const [running, setRunning] = useState(false);

  const root = project?.trusted ? project.root : null;
  const mods = androidModulesOf(model);
  const primaryMod = mods.find((m) => m.info.kind === "application") ?? mods[0] ?? null;
  const primaryPath = primaryMod?.path ?? null;

  useEffect(() => {
    if (!root || !primaryPath) return;
    let active = true;
    void call(commands.androidGeneratedSourcesStatus(primaryPath))
      .then((hasGenerated) => {
        if (active) setMissingRoot(hasGenerated ? null : root);
      })
      .catch(() => {
        if (active) setMissingRoot(null);
      });
    return () => {
      active = false;
    };
  }, [root, primaryPath]);

  if (!root || !primaryPath || missingRoot !== root || dismissedRoot === root) return null;

  const handleGenerate = () => {
    setRunning(true);
    void generateAndroidSources()
      .then((ok) => {
        if (ok) setMissingRoot(null);
      })
      .finally(() => setRunning(false));
  };

  return (
    <div className={styles.banner} role="status">
      <Icon name="info" size={14} />
      <span className={styles.message}>
        <T>Android generated sources (R, BuildConfig, ViewBinding) are not built yet.</T>
      </span>
      <Button size="small" disabled={running} onClick={handleGenerate}>
        {running ? <T>Generating…</T> : <T>Generate Sources</T>}
      </Button>
      <IconButton icon="close" size="small" title="Dismiss" onClick={() => setDismissedRoot(root)} />
    </div>
  );
}
