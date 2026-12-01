//! Android App run pipeline: ensure device / AVD is ready → build APK with Gradle → locate APK
//! via `output-metadata.json` → `adb install` → `adb shell am start` (or deep link / wait for JDWP
//! debugger). Streams every step into the Run console and cancels cleanly on Stop.

use crate::{OutputChunk, RunConfig};
use ide_core::CancellationToken;
use ide_core::process::{kill_tree, own_group, prepare};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Structured marker printed on stdout when launched with `waitForDebugger = "true"`.
/// Format: `OPENIDEA_ANDROID_JDWP=<serial>|<port>|<pid>|<package>`
pub const JDWP_READY_PREFIX: &str = "OPENIDEA_ANDROID_JDWP=";

fn capitalize_ascii(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

/// Resolves the module directory relative to the Gradle build directory (`:app` → `<build>/app`).
pub fn module_dir_for(build_dir: &Path, module_path: &str) -> PathBuf {
    let trimmed = module_path.trim().trim_start_matches(':');
    if trimmed.is_empty() { build_dir.to_path_buf() } else { build_dir.join(trimmed.replace(':', "/")) }
}

/// Builds the Gradle assemble task name (`:app:assembleDebug`).
pub fn assemble_task_for(module_path: &str, variant: &str) -> String {
    let variant = if variant.trim().is_empty() { "debug" } else { variant.trim() };
    let task = format!("assemble{}", capitalize_ascii(variant));
    let module = module_path.trim();
    if module.is_empty() || module == ":" {
        task
    } else if module.starts_with(':') {
        format!("{module}:{task}")
    } else {
        format!(":{module}:{task}")
    }
}

/// Executes the full Android build → install → launch pipeline, returning an exit code (`0` on
/// success).
pub fn execute_launch(
    build_dir: &Path,
    config: &RunConfig,
    sdk_root: Option<&Path>,
    gradle_command: &Path,
    gradle_env: &BTreeMap<String, String>,
    cancel: &CancellationToken,
    emit: &(dyn Fn(OutputChunk) + Sync),
) -> i32 {
    let sys = |msg: &str| emit(OutputChunk::System { text: format!("{msg}\n") });
    let err = |msg: &str| emit(OutputChunk::Stderr { text: format!("{msg}\n") });

    let params = &config.extras.params;
    let module = params.get("module").map(String::as_str).unwrap_or(":app").trim();
    let variant = params.get("variant").map(String::as_str).filter(|s| !s.trim().is_empty()).unwrap_or("debug").trim();
    let target = params.get("device").map(String::as_str);
    let launch_mode = params.get("launch").map(String::as_str).unwrap_or("default").trim();
    let specified_activity = params.get("activity").map(String::as_str).unwrap_or("").trim();
    let deep_link = params.get("deepLink").map(String::as_str).unwrap_or("").trim();
    let clear_data = params.get("clearData").is_some_and(|v| v == "true" || v == "1");
    let wait_for_debugger = params.get("waitForDebugger").is_some_and(|v| v == "true" || v == "1");
    let install_flags: Vec<String> = params
        .get("installFlags")
        .map(|s| s.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_else(|| vec!["-r".into(), "-t".into()]);

    // 1. Ensure device / emulator is ready.
    let serial = match ide_android::ensure_device_ready(target, sdk_root, cancel, &|status| sys(status)) {
        Ok(serial) => serial,
        Err(e) => {
            err(&e.message);
            return 1;
        }
    };
    let abi = ide_android::device_props(&serial, sdk_root).ok().and_then(|p| p.abi);
    sys(&format!("Target device: {serial}{}", abi.as_deref().map(|a| format!(" ({a})")).unwrap_or_default()));

    // 2. Build APK with Gradle.
    let task = assemble_task_for(module, variant);
    sys(&format!("Executing {} {task}...", gradle_command.display()));
    let mut env = gradle_env.clone();
    for (k, v) in &config.env {
        env.insert(k.clone(), v.clone());
    }
    if let Some(sdk) = sdk_root {
        let sdk_str = sdk.to_string_lossy().into_owned();
        env.entry("ANDROID_HOME".into()).or_insert_with(|| sdk_str.clone());
        env.entry("ANDROID_SDK_ROOT".into()).or_insert(sdk_str);
    }
    let build_code = run_streaming_command(gradle_command, std::slice::from_ref(&task), build_dir, &env, cancel, emit);
    if build_code != 0 {
        if cancel.is_cancelled() {
            sys("Build cancelled.");
        } else {
            err(&format!("Gradle task {task} failed with exit code {build_code}."));
        }
        return build_code;
    }

    // 3. Locate built APK.
    let mod_dir = module_dir_for(build_dir, module);
    let Some(built) = ide_android::find_built_apk(&mod_dir, variant, abi.as_deref()) else {
        err(&format!("Could not find built APK for variant '{variant}' under {}/build/outputs/apk", mod_dir.display()));
        return 1;
    };
    sys(&format!("Installing {} on {serial}...", built.path.display()));

    // 4. Optional pm clear, then adb install.
    let manifest_launch = ide_android::find_launcher_activity(&mod_dir, variant, built.application_id.as_deref());
    let package = built.application_id.clone().or_else(|| manifest_launch.as_ref().map(|(pkg, _)| pkg.clone()));

    if clear_data && let Some(pkg) = package.as_deref() {
        sys(&format!("Clearing app data for {pkg}..."));
        let _ = ide_android::adb_clear_data(sdk_root, &serial, pkg, cancel);
    }

    match ide_android::adb_install(sdk_root, &serial, &built.path, &install_flags, cancel) {
        Ok(out) => {
            if !out.is_empty() {
                emit(OutputChunk::Stdout { text: format!("{out}\n") });
            }
        }
        Err(e) => {
            err(&e.message);
            return 1;
        }
    }

    if launch_mode == "nothing" {
        sys("APK installed (Launch: Nothing).");
        return 0;
    }

    // 5. Launch Activity or Deep Link.
    let launch_result = if launch_mode == "url" || (!deep_link.is_empty() && launch_mode != "activity") {
        if deep_link.is_empty() {
            err("Launch mode is URL but no deep link URL was configured.");
            return 1;
        }
        sys(&format!("Launching URL {deep_link} on {serial}..."));
        ide_android::adb_launch_deep_link(sdk_root, &serial, deep_link, package.as_deref(), wait_for_debugger, cancel)
    } else {
        let component = if launch_mode == "activity" && !specified_activity.is_empty() {
            match package.as_deref() {
                Some(pkg) => ide_android::format_component(pkg, specified_activity),
                None => specified_activity.to_owned(),
            }
        } else if let Some((_, comp)) = &manifest_launch {
            comp.clone()
        } else {
            err(
                "Could not determine default Launcher Activity from AndroidManifest.xml. Specify an Activity in the Run Configuration.",
            );
            return 1;
        };
        sys(&format!(
            "Launching {component} on {serial}{}...",
            if wait_for_debugger { " (waiting for debugger)" } else { "" }
        ));
        ide_android::adb_launch_activity(sdk_root, &serial, &component, wait_for_debugger, cancel)
    };

    match launch_result {
        Ok(out) => {
            if !out.is_empty() {
                emit(OutputChunk::Stdout { text: format!("{out}\n") });
            }
        }
        Err(e) => {
            err(&e.message);
            return 1;
        }
    }

    // 6. If debugging, wait for the process PID and forward JDWP to a local TCP port.
    if wait_for_debugger {
        let Some(pkg) = package.as_deref() else {
            err("Cannot attach debugger: unknown applicationId.");
            return 1;
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut pid = None;
        while Instant::now() < deadline && !cancel.is_cancelled() {
            if let Ok(Some(found)) = ide_android::adb_pidof(sdk_root, &serial, pkg, cancel) {
                pid = Some(found);
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let Some(pid) = pid else {
            err(&format!("Timed out waiting for process '{pkg}' to start on {serial}."));
            return 1;
        };
        match ide_android::adb_forward_jdwp(sdk_root, &serial, pid) {
            Ok(port) => {
                sys(&format!("Forwarded JDWP for {pkg} (pid {pid}) on {serial} -> 127.0.0.1:{port}"));
                emit(OutputChunk::Stdout { text: format!("{JDWP_READY_PREFIX}{serial}|{port}|{pid}|{pkg}\n") });
            }
            Err(e) => {
                err(&e.message);
                return 1;
            }
        }
    }

    0
}

fn run_streaming_command(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    cancel: &CancellationToken,
    emit: &(dyn Fn(OutputChunk) + Sync),
) -> i32 {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = match prepare(own_group(&mut cmd)).spawn() {
        Ok(c) => c,
        Err(e) => {
            emit(OutputChunk::Stderr { text: format!("Failed to start {}: {e}\n", program.display()) });
            return 1;
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    std::thread::scope(|scope| {
        if let Some(out) = stdout {
            scope.spawn(move || {
                let mut reader = BufReader::new(out);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    emit(OutputChunk::Stdout { text: std::mem::take(&mut line) });
                }
            });
        }
        if let Some(err_pipe) = stderr {
            scope.spawn(move || {
                let mut reader = BufReader::new(err_pipe);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    emit(OutputChunk::Stderr { text: std::mem::take(&mut line) });
                }
            });
        }
        loop {
            if cancel.is_cancelled() {
                kill_tree(&mut child);
                let _ = child.wait();
                return 130;
            }
            match child.try_wait() {
                Ok(Some(status)) => return status.code().unwrap_or(1),
                Ok(None) => std::thread::sleep(Duration::from_millis(40)),
                Err(_) => return 1,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_gradle_assemble_tasks_and_module_dirs() {
        assert_eq!(assemble_task_for(":app", "debug"), ":app:assembleDebug");
        assert_eq!(assemble_task_for("app", "freeRelease"), ":app:assembleFreeRelease");
        assert_eq!(assemble_task_for(":", "debug"), "assembleDebug");
        assert_eq!(module_dir_for(Path::new("/proj"), ":libs:demo"), PathBuf::from("/proj/libs/demo"));
    }
}
