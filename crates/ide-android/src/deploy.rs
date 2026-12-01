//! Building, locating, installing, launching and inspecting Android APKs on connected devices
//! via `adb`, using argument lists only (never shell string interpolation).

use crate::{adb_executable, adb_in_sdk, device_props, devices, launch_avd, process};
use ide_core::error::ErrorKind;
use ide_core::{CancellationToken, IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const ADB_INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const ADB_CMD_TIMEOUT: Duration = Duration::from_secs(30);
const EMULATOR_BOOT_TIMEOUT: Duration = Duration::from_secs(120);

/// A debuggable (JDWP-capable) Android process currently running on a device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidDebugProcess {
    pub pid: u32,
    /// Package or process name from `ps` (falls back to `pid <n>` if unnamed).
    pub name: String,
}

/// Resolved APK path and optional `applicationId` from AGP's `output-metadata.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltApk {
    pub path: PathBuf,
    pub application_id: Option<String>,
}

fn resolve_adb(sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| {
            IdeError::unavailable(
                "adb was not found: install Android SDK platform-tools, or configure Settings › Languages & Frameworks › Android SDK",
            )
        })
}

/// Splits a camelCase variant name (`freeDebug`, `demoFullRelease`) into path segments
/// (`["free", "debug"]`, `["demoFull", "release"]`) for AGP's `build/outputs/apk/` layout.
fn variant_apk_dirs(outputs_apk: &Path, variant: &str) -> Vec<PathBuf> {
    let mut dirs = vec![outputs_apk.join(variant)];
    // AGP nests flavored builds under `<flavor>/<buildType>`, e.g. `free/debug`.
    for (idx, ch) in variant.char_indices().skip(1) {
        if ch.is_ascii_uppercase() {
            let prefix = &variant[..idx];
            let suffix = ch.to_ascii_lowercase().to_string() + &variant[idx + 1..];
            dirs.push(outputs_apk.join(prefix).join(suffix));
        }
    }
    dirs
}

/// Locates the built APK for `variant` under `<module_dir>/build/outputs/apk`, reading AGP's
/// `output-metadata.json` when present and matching `preferred_abi` for ABI-split APKs.
pub fn find_built_apk(module_dir: &Path, variant: &str, preferred_abi: Option<&str>) -> Option<BuiltApk> {
    let outputs_apk = module_dir.join("build/outputs/apk");
    for dir in variant_apk_dirs(&outputs_apk, variant) {
        let meta = dir.join("output-metadata.json");
        if let Ok(text) = std::fs::read_to_string(&meta)
            && let Some(found) = parse_output_metadata(&text, &dir, preferred_abi)
            && found.path.is_file()
        {
            return Some(found);
        }
    }
    // Fallback: recursive scan for the newest non-androidTest APK matching the variant.
    let mut candidates = Vec::new();
    collect_apks(&outputs_apk, &mut candidates);
    let variant_lower = variant.to_ascii_lowercase();
    candidates.retain(|p| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_lowercase();
        !name.contains("androidtest")
    });
    candidates.sort_by_key(|p| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_lowercase();
        let matches_variant = name.contains(&variant_lower);
        let mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
        (std::cmp::Reverse(matches_variant), std::cmp::Reverse(mtime))
    });
    candidates.into_iter().next().map(|path| BuiltApk { path, application_id: None })
}

fn collect_apks(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_apks(&path, out);
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("apk")) {
            out.push(path);
        }
    }
}

/// Parses AGP's `output-metadata.json` and picks the best APK element for `preferred_abi`.
pub fn parse_output_metadata(json: &str, apk_dir: &Path, preferred_abi: Option<&str>) -> Option<BuiltApk> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let application_id = value.get("applicationId").and_then(|v| v.as_str()).map(str::to_owned);
    let elements = value.get("elements").and_then(|v| v.as_array())?;
    let abi_of = |el: &serde_json::Value| -> Option<String> {
        el.get("filters")?
            .as_array()?
            .iter()
            .find(|f| f.get("filterType").and_then(|t| t.as_str()) == Some("ABI"))
            .and_then(|f| f.get("value").and_then(|v| v.as_str()))
            .map(str::to_owned)
    };
    let chosen = preferred_abi
        .and_then(|abi| elements.iter().find(|el| abi_of(el).as_deref() == Some(abi)))
        .or_else(|| elements.iter().find(|el| abi_of(el).is_none()))
        .or_else(|| elements.first())?;
    let output_file = chosen.get("outputFile").and_then(|v| v.as_str())?;
    Some(BuiltApk { path: apk_dir.join(output_file), application_id })
}

fn capitalize_ascii(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

/// Finds the default launcher `(package, component)` from merged or source `AndroidManifest.xml`.
pub fn find_launcher_activity(
    module_dir: &Path,
    variant: &str,
    fallback_package: Option<&str>,
) -> Option<(String, String)> {
    let cap = capitalize_ascii(variant);
    let candidates = [
        module_dir.join(format!(
            "build/intermediates/merged_manifest/{variant}/process{cap}MainManifest/AndroidManifest.xml"
        )),
        module_dir.join(format!("build/intermediates/merged_manifest/{variant}/AndroidManifest.xml")),
        module_dir.join(format!("build/intermediates/merged_manifests/{variant}/AndroidManifest.xml")),
        module_dir.join("src/main/AndroidManifest.xml"),
    ];
    for manifest in candidates {
        if let Ok(xml) = std::fs::read_to_string(&manifest)
            && let Some(found) = parse_manifest_launcher(&xml, fallback_package)
        {
            return Some(found);
        }
    }
    None
}

/// Extracts `(package, component)` for the first `<activity>` or `<activity-alias>` declaring
/// `MAIN` + `LAUNCHER` in `manifest_xml`.
pub fn parse_manifest_launcher(manifest_xml: &str, fallback_package: Option<&str>) -> Option<(String, String)> {
    let manifest_pkg = extract_tag_attr(manifest_xml, "manifest", "package");
    let package = fallback_package.filter(|s| !s.is_empty()).map(str::to_owned).or(manifest_pkg)?;

    for tag in ["activity", "activity-alias"] {
        for block in tag_blocks(manifest_xml, tag) {
            if block.contains("android.intent.action.MAIN")
                && block.contains("android.intent.category.LAUNCHER")
                && let Some(raw_name) = extract_attr_from_opening(block, "android:name")
            {
                let component = format_component(&package, &raw_name);
                return Some((package, component));
            }
        }
    }
    None
}

/// Formats `<package>/<activity>` according to `am start -n` rules.
pub fn format_component(package: &str, activity: &str) -> String {
    let activity = activity.trim();
    if activity.contains('/') {
        return activity.to_owned();
    }
    if activity.contains('.') { format!("{package}/{activity}") } else { format!("{package}/.{activity}") }
}

fn extract_tag_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let needle = format!("<{tag}");
    let start = xml.find(&needle)?;
    let rest = &xml[start..];
    let end = rest.find('>')?;
    extract_attr_from_opening(&rest[..=end], attr)
}

fn extract_attr_from_opening(tag_text: &str, attr: &str) -> Option<String> {
    let open_end = tag_text.find('>')?;
    let head = &tag_text[..open_end];
    let mut from = 0;
    while let Some(pos) = head[from..].find(attr) {
        let at = from + pos;
        from = at + attr.len();
        let before_ok = at == 0 || head[..at].ends_with(|c: char| c.is_whitespace());
        if !before_ok {
            continue;
        }
        let after = head[from..].trim_start();
        let Some(after) = after.strip_prefix('=') else { continue };
        let after = after.trim_start();
        let quote = after.chars().next()?;
        if quote != '"' && quote != '\'' {
            continue;
        }
        let val = after[1..].split(quote).next()?;
        if !val.is_empty() {
            return Some(val.to_owned());
        }
    }
    None
}

fn tag_blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut blocks = Vec::new();
    let mut from = 0;
    while let Some(pos) = xml[from..].find(&open) {
        let start = from + pos;
        let after_open = start + open.len();
        let next = xml[after_open..].chars().next();
        if !matches!(next, Some(c) if c.is_whitespace() || c == '>' || c == '/') {
            from = after_open;
            continue;
        }
        let Some(gt_rel) = xml[after_open..].find('>') else { break };
        let open_end = after_open + gt_rel;
        if xml[..open_end].ends_with('/') {
            // Self-closing tag: has no child intent-filter elements.
            from = open_end + 1;
            continue;
        }
        let Some(end_rel) = xml[open_end + 1..].find(&close) else { break };
        let end = open_end + 1 + end_rel + close.len();
        blocks.push(&xml[start..end]);
        from = end;
    }
    blocks
}

/// Ensures `target` (a device serial, `avd:<name>`, or `None` for auto-pick) is online and booted,
/// launching an AVD if needed. Returns the resolved online device serial.
pub fn ensure_device_ready(
    target: Option<&str>,
    sdk_root: Option<&Path>,
    cancel: &CancellationToken,
    on_status: &dyn Fn(&str),
) -> IdeResult<String> {
    let adb = resolve_adb(sdk_root)?;
    let target = target.map(str::trim).filter(|s| !s.is_empty());

    if let Some(avd_name) = target.and_then(|t| t.strip_prefix("avd:")) {
        // Reuse an already-running emulator hosting this AVD when present.
        if let Some(existing) = find_running_emulator_for_avd(avd_name, sdk_root) {
            adb_wait_for_boot(&adb, &existing, EMULATOR_BOOT_TIMEOUT, cancel)?;
            return Ok(existing);
        }
        let before: HashSet<String> = devices().unwrap_or_default().into_iter().map(|d| d.serial).collect();
        on_status(&format!("Starting Android emulator '{avd_name}'..."));
        launch_avd(avd_name, false, sdk_root)?;
        let deadline = Instant::now() + EMULATOR_BOOT_TIMEOUT;
        while Instant::now() < deadline {
            if cancel.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            if let Some(found) = find_running_emulator_for_avd(avd_name, sdk_root) {
                adb_wait_for_boot(&adb, &found, EMULATOR_BOOT_TIMEOUT, cancel)?;
                return Ok(found);
            }
            if let Ok(list) = devices()
                && let Some(new_emu) = list
                    .into_iter()
                    .find(|d| d.is_online() && d.serial.starts_with("emulator-") && !before.contains(&d.serial))
            {
                adb_wait_for_boot(&adb, &new_emu.serial, EMULATOR_BOOT_TIMEOUT, cancel)?;
                return Ok(new_emu.serial);
            }
            std::thread::sleep(Duration::from_millis(750));
        }
        return Err(IdeError::new(
            ErrorKind::TimedOut,
            format!("Timed out waiting for Android emulator '{avd_name}' to boot"),
        ));
    }

    let list = devices()?;
    if let Some(serial) = target {
        let Some(dev) = list.iter().find(|d| d.serial == serial) else {
            return Err(IdeError::unavailable(format!("Android device '{serial}' is not connected")));
        };
        if !dev.is_online() {
            return Err(IdeError::unavailable(format!(
                "Android device '{serial}' is not ready (state: {})",
                dev.state
            )));
        }
        return Ok(serial.to_owned());
    }

    if let Some(online) = list.into_iter().find(|d| d.is_online()) {
        return Ok(online.serial);
    }

    Err(IdeError::unavailable(
        "No online Android device found. Connect a device with USB debugging enabled or start an AVD from the device chooser.",
    ))
}

fn find_running_emulator_for_avd(avd_name: &str, sdk_root: Option<&Path>) -> Option<String> {
    let list = devices().ok()?;
    for dev in list.into_iter().filter(|d| d.is_online() && d.serial.starts_with("emulator-")) {
        if let Ok(props) = device_props(&dev.serial, sdk_root)
            && props.avd_name.as_deref() == Some(avd_name)
        {
            return Some(dev.serial);
        }
    }
    None
}

/// Waits until `sys.boot_completed` is `1` on `serial`.
pub fn adb_wait_for_boot(adb: &Path, serial: &str, timeout: Duration, cancel: &CancellationToken) -> IdeResult<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cancel.is_cancelled() {
            return Err(IdeError::cancelled());
        }
        let mut cmd = Command::new(adb);
        cmd.args(["-s", serial, "shell", "getprop", "sys.boot_completed"]);
        if let Ok(out) = process::run(cmd, Duration::from_secs(5), Some(cancel))
            && out.success
            && out.stdout.trim() == "1"
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(IdeError::new(ErrorKind::TimedOut, format!("Timed out waiting for {serial} to finish booting")))
}

/// Installs `apk` on `serial` via `adb -s <serial> install <flags...> <apk>`.
pub fn adb_install(
    sdk_root: Option<&Path>,
    serial: &str,
    apk: &Path,
    flags: &[String],
    cancel: &CancellationToken,
) -> IdeResult<String> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "install"]);
    for flag in flags {
        if !flag.is_empty() {
            cmd.arg(flag);
        }
    }
    cmd.arg(apk);
    let out = process::run(cmd, ADB_INSTALL_TIMEOUT, Some(cancel))?;
    let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_owned();
    if out.success && !combined.contains("Failure [") {
        Ok(combined)
    } else {
        Err(IdeError::unavailable(if combined.is_empty() {
            format!("adb install failed on {serial}")
        } else {
            format!("adb install failed: {combined}")
        }))
    }
}

/// Clears app data (`adb shell pm clear <package>`).
pub fn adb_clear_data(
    sdk_root: Option<&Path>,
    serial: &str,
    package: &str,
    cancel: &CancellationToken,
) -> IdeResult<()> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "pm", "clear", package]);
    let _ = process::run(cmd, ADB_CMD_TIMEOUT, Some(cancel))?;
    Ok(())
}

/// Launches `component` (`pkg/.Activity`) via `adb shell am start`.
pub fn adb_launch_activity(
    sdk_root: Option<&Path>,
    serial: &str,
    component: &str,
    wait_for_debugger: bool,
    cancel: &CancellationToken,
) -> IdeResult<String> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "am", "start"]);
    if wait_for_debugger {
        cmd.arg("-D");
    }
    cmd.args(["-n", component, "-a", "android.intent.action.MAIN", "-c", "android.intent.category.LAUNCHER"]);
    let out = process::run(cmd, ADB_CMD_TIMEOUT, Some(cancel))?;
    let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_owned();
    if out.success && !combined.contains("Error type") && !combined.contains("Error:") {
        Ok(combined)
    } else {
        Err(IdeError::unavailable(format!("adb am start failed: {combined}")))
    }
}

/// Launches a deep link URI via `adb shell am start -a android.intent.action.VIEW -d <url>`.
pub fn adb_launch_deep_link(
    sdk_root: Option<&Path>,
    serial: &str,
    url: &str,
    package: Option<&str>,
    wait_for_debugger: bool,
    cancel: &CancellationToken,
) -> IdeResult<String> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "am", "start"]);
    if wait_for_debugger {
        cmd.arg("-D");
    }
    cmd.args(["-a", "android.intent.action.VIEW", "-d", url]);
    if let Some(pkg) = package.filter(|p| !p.is_empty()) {
        cmd.arg(pkg);
    }
    let out = process::run(cmd, ADB_CMD_TIMEOUT, Some(cancel))?;
    let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_owned();
    if out.success && !combined.contains("Error type") && !combined.contains("Error:") {
        Ok(combined)
    } else {
        Err(IdeError::unavailable(format!("adb am start failed: {combined}")))
    }
}

/// Returns the PID of `package` on `serial` via `adb shell pidof -s <package>`, or `None`.
pub fn adb_pidof(
    sdk_root: Option<&Path>,
    serial: &str,
    package: &str,
    cancel: &CancellationToken,
) -> IdeResult<Option<u32>> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "pidof", "-s", package]);
    let out = process::run(cmd, ADB_CMD_TIMEOUT, Some(cancel))?;
    if !out.success {
        return Ok(None);
    }
    Ok(out.stdout.split_whitespace().next().and_then(|s| s.parse::<u32>().ok()))
}

/// Creates a local TCP forward to `jdwp:<pid>` (`adb forward tcp:0 jdwp:<pid>`) and returns the
/// allocated local port.
pub fn adb_forward_jdwp(sdk_root: Option<&Path>, serial: &str, pid: u32) -> IdeResult<u16> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "forward", "tcp:0", &format!("jdwp:{pid}")]);
    let out = process::run(cmd, ADB_CMD_TIMEOUT, None)?;
    if !out.success {
        return Err(IdeError::unavailable(format!("adb forward failed: {}", out.stderr.trim())));
    }
    out.stdout
        .trim()
        .parse::<u16>()
        .map_err(|_| IdeError::new(ErrorKind::Protocol, format!("unexpected adb forward port: {}", out.stdout.trim())))
}

/// Removes a previously created local TCP forward (`adb forward --remove tcp:<port>`).
pub fn adb_remove_forward(sdk_root: Option<&Path>, serial: &str, port: u16) -> IdeResult<()> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "forward", "--remove", &format!("tcp:{port}")]);
    let _ = process::run(cmd, ADB_CMD_TIMEOUT, None)?;
    Ok(())
}

/// Lists all running processes on `serial` as `PID -> process name` from `adb shell ps`.
pub fn adb_process_map(sdk_root: Option<&Path>, serial: &str) -> IdeResult<HashMap<u32, String>> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(&adb);
    cmd.args(["-s", serial, "shell", "ps", "-A", "-o", "PID,NAME"]);
    let out = process::run(cmd, ADB_CMD_TIMEOUT, None)?;
    if out.success {
        let map = parse_ps_output(&out.stdout);
        if !map.is_empty() {
            return Ok(map);
        }
    }
    // Older Android (API < 26) uses plain `ps`.
    let mut fallback = Command::new(adb);
    fallback.args(["-s", serial, "shell", "ps"]);
    let out = process::run(fallback, ADB_CMD_TIMEOUT, None)?;
    Ok(parse_ps_output(&out.stdout))
}

/// Lists debuggable (JDWP-attached) processes currently alive on `serial`.
pub fn adb_debuggable_processes(sdk_root: Option<&Path>, serial: &str) -> IdeResult<Vec<AndroidDebugProcess>> {
    let adb = resolve_adb(sdk_root)?;
    // `adb jdwp` streams PIDs and blocks; reading for a short slice captures all current JDWP PIDs.
    let cancel = CancellationToken::new();
    let cancel_timer = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        cancel_timer.cancel();
    });
    let mut jdwp_pids = Vec::new();
    let mut cmd = Command::new(&adb);
    cmd.args(["-s", serial, "jdwp"]);
    let mut parse = |line: &str| line.trim().parse::<u32>().ok();
    let _ = process::stream_batched(cmd, &cancel, Duration::from_millis(100), 256, &mut parse, &mut |batch| {
        jdwp_pids.extend(batch)
    });
    jdwp_pids.sort_unstable();
    jdwp_pids.dedup();
    let names = adb_process_map(sdk_root, serial).unwrap_or_default();
    let mut out: Vec<AndroidDebugProcess> = jdwp_pids
        .into_iter()
        .map(|pid| AndroidDebugProcess { pid, name: names.get(&pid).cloned().unwrap_or_else(|| format!("pid {pid}")) })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.pid.cmp(&b.pid)));
    Ok(out)
}

/// Parses both `ps -A -o PID,NAME` and standard `ps` output into `pid -> name`.
pub fn parse_ps_output(output: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 2 {
            continue;
        }
        if let Ok(pid) = fields[0].parse::<u32>() {
            map.insert(pid, fields[fields.len() - 1].to_owned());
        } else if fields.len() >= 3
            && let Ok(pid) = fields[1].parse::<u32>()
        {
            map.insert(pid, fields[fields.len() - 1].to_owned());
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_abi_matching_or_universal_apk_from_output_metadata() {
        let json = r#"{
          "applicationId": "com.example.shop",
          "elements": [
            { "filters": [{ "filterType": "ABI", "value": "x86_64" }], "outputFile": "app-x86_64-debug.apk" },
            { "filters": [{ "filterType": "ABI", "value": "arm64-v8a" }], "outputFile": "app-arm64-v8a-debug.apk" },
            { "filters": [], "outputFile": "app-universal-debug.apk" }
          ]
        }"#;
        let dir = Path::new("/proj/app/build/outputs/apk/debug");
        let arm = parse_output_metadata(json, dir, Some("arm64-v8a")).unwrap();
        assert_eq!(arm.path, dir.join("app-arm64-v8a-debug.apk"));
        assert_eq!(arm.application_id.as_deref(), Some("com.example.shop"));

        let fallback = parse_output_metadata(json, dir, Some("armeabi-v7a")).unwrap();
        assert_eq!(fallback.path, dir.join("app-universal-debug.apk"));
    }

    #[test]
    fn finds_launcher_activity_in_manifest() {
        let xml = r#"
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="com.example.demo">
  <application>
    <activity android:name=".SettingsActivity" />
    <activity android:name=".MainActivity" android:exported="true">
      <intent-filter>
        <action android:name="android.intent.action.MAIN" />
        <category android:name="android.intent.category.LAUNCHER" />
      </intent-filter>
    </activity>
  </application>
</manifest>
"#;
        let (pkg, comp) = parse_manifest_launcher(xml, None).unwrap();
        assert_eq!(pkg, "com.example.demo");
        assert_eq!(comp, "com.example.demo/.MainActivity");

        let (pkg2, comp2) = parse_manifest_launcher(xml, Some("com.example.demo.dev")).unwrap();
        assert_eq!(pkg2, "com.example.demo.dev");
        assert_eq!(comp2, "com.example.demo.dev/.MainActivity");
    }

    #[test]
    fn parses_ps_both_modern_and_legacy_formats() {
        let modern = "PID NAME\n 4242 com.example.app\n 5120 com.android.systemui\n";
        let m = parse_ps_output(modern);
        assert_eq!(m.get(&4242).map(String::as_str), Some("com.example.app"));
        assert_eq!(m.get(&5120).map(String::as_str), Some("com.android.systemui"));

        let legacy = "USER PID PPID VSIZE RSS WCHAN PC NAME\nu0_a123 9988 100 12345 6789 0 0 com.example.legacy\n";
        let l = parse_ps_output(legacy);
        assert_eq!(l.get(&9988).map(String::as_str), Some("com.example.legacy"));
    }
}
