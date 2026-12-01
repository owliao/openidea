//! Project-scoped Android host operations (pure-Rust `res/` resource indexing/resolution and
//! Android Lint execution/report parsing). Runs on the project host so both desktop and remote
//! (`openidea-server`) windows work identically.

use crate::Host;
use ide_android::{AndroidLintIssue, AndroidMergedManifest, AndroidResourceEntry, ApkAnalysis, ApkDiff};
use ide_command::command;
use ide_core::process::prepare;
use ide_core::{IdeError, IdeResult};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Indexes all Android `res/` declarations in the open project (pure disk scan; safe in restricted mode).
#[command(trust = always)]
pub async fn android_resources(host: &Host, window: &str) -> IdeResult<Vec<AndroidResourceEntry>> {
    let root = host.project(window)?.root.clone();
    super::blocking(move || Ok(ide_android::index_project_resources(&root))).await
}

/// Resolves all Android resource declarations matching `(res_type, name)` in the open project.
#[command(trust = always)]
pub async fn android_resolve_resource(
    host: &Host,
    window: &str,
    res_type: String,
    name: String,
) -> IdeResult<Vec<AndroidResourceEntry>> {
    let root = host.project(window)?.root.clone();
    super::blocking(move || Ok(ide_android::resolve_project_resource(&root, &res_type, &name))).await
}

/// Reads an existing Android Lint XML report (`lint-results-<variant>.xml`) without running Gradle.
#[command(trust = always)]
pub async fn android_lint_report(
    host: &Host,
    window: &str,
    module: String,
    variant: String,
) -> IdeResult<Vec<AndroidLintIssue>> {
    let root = host.project(window)?.root.clone();
    super::blocking(move || {
        let mod_dir = ide_run::android::module_dir_for(&root, &module);
        Ok(ide_android::read_lint_report(&mod_dir, &variant))
    })
    .await
}

/// Runs Gradle Android Lint (`:<module>:lint<Variant>`) and returns parsed diagnostics.
#[command(trust = trusted)]
pub async fn android_run_lint(
    host: &Host,
    window: &str,
    module: String,
    variant: String,
) -> IdeResult<Vec<AndroidLintIssue>> {
    let project = host.project(window)?;
    let root = project.root.clone();
    let settings = project.settings.effective();
    super::blocking(move || {
        let mod_dir = ide_run::android::module_dir_for(&root, &module);
        let gradle_cmd = ide_sdk::apply::gradle_command(&root, &root, &settings);
        let gradle_cmd_str = gradle_cmd.to_string_lossy().into_owned();
        let release = ide_sdk::java::project_java_version(&mod_dir);
        let mut env = ide_sdk::apply::gradle_build_env(&root, &root, &gradle_cmd_str, &settings, release);
        if let Some(sdk) = ide_sdk::apply::setting_path(&root, &settings.languages.android.sdk)
            .or_else(|| ide_android::resolve_sdk(None, Some(&root)).map(|info| PathBuf::from(info.root)))
        {
            let s = sdk.to_string_lossy().into_owned();
            env.entry("ANDROID_HOME".into()).or_insert_with(|| s.clone());
            env.entry("ANDROID_SDK_ROOT".into()).or_insert(s);
        }

        let task = ide_android::lint_task_for(&module, &variant);
        let mut cmd = Command::new(&gradle_cmd);
        cmd.arg(&task).current_dir(&root).envs(&env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = prepare(&mut cmd).output()?;
        let issues = ide_android::read_lint_report(&mod_dir, &variant);
        // AGP may exit non-zero when lint finds errors (`abortOnError = true`); still return parsed issues.
        if !output.status.success() && issues.is_empty() && ide_android::find_lint_report(&mod_dir, &variant).is_none()
        {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            let tail: Vec<&str> = detail.lines().filter(|l| !l.trim().is_empty()).collect();
            let summary = tail[tail.len().saturating_sub(6)..].join("\n");
            return Err(IdeError::unavailable(if summary.is_empty() {
                format!("Gradle task {task} failed ({})", output.status)
            } else {
                summary
            }));
        }
        Ok(issues)
    })
    .await
}

/// Inspects an `.apk` or `.aab` archive on disk (ZIP size breakdown, DEX stats, AXML Manifest).
#[command(trust = always)]
pub async fn android_apk_inspect(_host: &Host, path: String) -> IdeResult<ApkAnalysis> {
    super::blocking(move || ide_android::inspect_apk(std::path::Path::new(&path))).await
}

/// Compares two `.apk` or `.aab` archives entry-by-entry.
#[command(trust = always)]
pub async fn android_apk_diff(_host: &Host, old_path: String, new_path: String) -> IdeResult<ApkDiff> {
    super::blocking(move || ide_android::compare_apks(std::path::Path::new(&old_path), std::path::Path::new(&new_path)))
        .await
}

/// Locates AGP's merged `AndroidManifest.xml` and optional merger blame report (pure disk check).
#[command(trust = always)]
pub async fn android_merged_manifest(
    host: &Host,
    window: &str,
    module: String,
    variant: String,
) -> IdeResult<Option<AndroidMergedManifest>> {
    let root = host.project(window)?.root.clone();
    super::blocking(move || {
        let mod_dir = ide_run::android::module_dir_for(&root, &module);
        Ok(ide_android::find_merged_manifest(&mod_dir, &variant))
    })
    .await
}

/// Checks whether generated Android sources (`R`, BuildConfig, ViewBinding) exist for `module`.
#[command(trust = always)]
pub async fn android_generated_sources_status(host: &Host, window: &str, module: String) -> IdeResult<bool> {
    let root = host.project(window)?.root.clone();
    super::blocking(move || {
        let mod_dir = ide_run::android::module_dir_for(&root, &module);
        Ok(ide_android::has_generated_android_sources(&mod_dir))
    })
    .await
}

/// Runs Gradle `:<module>:compile<Variant>Sources` to generate Android `R`, BuildConfig and ViewBinding sources.
#[command(trust = trusted)]
pub async fn android_generate_sources(host: &Host, window: &str, module: String, variant: String) -> IdeResult<String> {
    let project = host.project(window)?;
    let root = project.root.clone();
    let settings = project.settings.effective();
    super::blocking(move || {
        let mod_dir = ide_run::android::module_dir_for(&root, &module);
        let gradle_cmd = ide_sdk::apply::gradle_command(&root, &root, &settings);
        let gradle_cmd_str = gradle_cmd.to_string_lossy().into_owned();
        let release = ide_sdk::java::project_java_version(&mod_dir);
        let mut env = ide_sdk::apply::gradle_build_env(&root, &root, &gradle_cmd_str, &settings, release);
        if let Some(sdk) = ide_sdk::apply::setting_path(&root, &settings.languages.android.sdk)
            .or_else(|| ide_android::resolve_sdk(None, Some(&root)).map(|info| PathBuf::from(info.root)))
        {
            let s = sdk.to_string_lossy().into_owned();
            env.entry("ANDROID_HOME".into()).or_insert_with(|| s.clone());
            env.entry("ANDROID_SDK_ROOT".into()).or_insert(s);
        }
        let task = ide_android::generate_sources_task_for(&module, &variant);
        let mut cmd = Command::new(&gradle_cmd);
        cmd.arg(&task).current_dir(&root).envs(&env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = prepare(&mut cmd).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            let tail: Vec<&str> = detail.lines().filter(|l| !l.trim().is_empty()).collect();
            let summary = tail[tail.len().saturating_sub(6)..].join("\n");
            return Err(IdeError::unavailable(if summary.is_empty() {
                format!("Gradle task {task} failed ({})", output.status)
            } else {
                summary
            }));
        }
        Ok(task)
    })
    .await
}

ide_command::domain!(
    android: android_resources,
    android_resolve_resource,
    android_lint_report,
    android_run_lint,
    android_apk_inspect,
    android_apk_diff,
    android_merged_manifest,
    android_generated_sources_status,
    android_generate_sources
);
