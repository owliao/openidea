//! Android Virtual Devices (AVDs) and device control: pure-Rust reading of `~/.android/avd/*.ini`
//! (so listing AVDs takes milliseconds without spawning Java `avdmanager`), plus launching and
//! stopping emulators and reading device properties via `adb`.

use crate::{adb_executable, adb_in_sdk, emulator_executable, emulator_in_sdk, process};
use ide_core::process::{own_group, prepare};
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const EMULATOR_STARTUP: Duration = Duration::from_secs(3);
const ADB_QUICK: Duration = Duration::from_secs(15);

/// An Android Virtual Device configured under `~/.android/avd/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidAvd {
    /// AVD name passed to `emulator -avd <name>`.
    pub name: String,
    /// Human-readable display name (`avd.ini.displayname`), falling back to `name`.
    pub display_name: String,
    /// System image target or API level (e.g. `android-36`, `android-35`).
    pub api_level: Option<String>,
    /// CPU ABI (`arm64-v8a`, `x86_64`, …).
    pub abi: Option<String>,
    /// Hardware profile (`pixel_9`, …).
    pub device_name: Option<String>,
}

/// Runtime properties of a connected Android device from `adb shell getprop`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidDeviceProps {
    pub release: Option<String>,
    pub sdk_int: Option<u32>,
    pub abi: Option<String>,
    pub avd_name: Option<String>,
}

/// Locates the AVD home directory (`ANDROID_AVD_HOME`, `ANDROID_USER_HOME/avd`, or `~/.android/avd`).
pub fn avd_home_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ANDROID_AVD_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(user_home) = std::env::var_os("ANDROID_USER_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(user_home).join("avd"));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)?;
    Some(home.join(".android/avd"))
}

/// Lists all AVDs configured on this machine, sorted by display name.
pub fn list_avds() -> Vec<AndroidAvd> {
    let Some(dir) = avd_home_dir() else { return Vec::new() };
    list_avds_in(&dir)
}

/// Lists all AVDs defined in `avd_dir` (`<name>.ini` + `<name>.avd/config.ini`).
pub fn list_avds_in(avd_dir: &Path) -> Vec<AndroidAvd> {
    let Ok(entries) = std::fs::read_dir(avd_dir) else { return Vec::new() };
    let mut avds = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("ini") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
        let Ok(ini_text) = std::fs::read_to_string(&path) else { continue };
        let ini = parse_ini(&ini_text);

        let avd_folder = ini
            .get("path")
            .map(PathBuf::from)
            .or_else(|| ini.get("path.rel").map(|rel| avd_dir.join(rel)))
            .unwrap_or_else(|| avd_dir.join(format!("{name}.avd")));
        let config =
            std::fs::read_to_string(avd_folder.join("config.ini")).map(|text| parse_ini(&text)).unwrap_or_default();

        let display_name = config
            .get("avd.ini.displayname")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| name.replace('_', " "));
        let api_level = ini
            .get("target")
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| config.get("image.sysdir.1").and_then(|s| extract_api_from_sysdir(s)));
        let abi = config.get("abi.type").filter(|s| !s.is_empty()).cloned();
        let device_name = config.get("hw.device.name").filter(|s| !s.is_empty()).cloned();

        avds.push(AndroidAvd { name, display_name, api_level, abi, device_name });
    }
    avds.sort_by(|a, b| {
        a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()).then_with(|| a.name.cmp(&b.name))
    });
    avds
}

fn parse_ini(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    map
}

fn extract_api_from_sysdir(sysdir: &str) -> Option<String> {
    sysdir.split(['/', '\\']).find(|seg| seg.starts_with("android-")).map(str::to_owned)
}

/// Launches AVD `avd` detached in its own process group. When `cold_boot` is true, passes
/// `-no-snapshot-load`.
pub fn launch_avd(avd: &str, cold_boot: bool, sdk_root: Option<&Path>) -> IdeResult<()> {
    let emulator = sdk_root.and_then(emulator_in_sdk).or_else(emulator_executable).ok_or_else(|| {
        IdeError::unavailable(
            "the Android emulator was not found: install it with the Android SDK Manager, or set ANDROID_HOME",
        )
    })?;
    start_emulator_with_args(&emulator, avd, cold_boot)
}

fn start_emulator_with_args(emulator: &Path, avd: &str, cold_boot: bool) -> IdeResult<()> {
    let safe_name: String = avd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let log_path = std::env::temp_dir().join(format!("openidea-emulator-{safe_name}.log"));
    let log = std::fs::File::create(&log_path)?;
    let mut cmd = Command::new(emulator);
    cmd.arg("-avd").arg(avd);
    if cold_boot {
        cmd.arg("-no-snapshot-load");
    }
    cmd.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    let mut child = prepare(own_group(&mut cmd)).spawn()?;
    let deadline = Instant::now() + EMULATOR_STARTUP;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            let output = std::fs::read_to_string(&log_path).unwrap_or_default();
            let tail: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
            let tail = tail[tail.len().saturating_sub(8)..].join("\n");
            return Err(IdeError::unavailable(if tail.is_empty() {
                format!("the emulator exited ({status})")
            } else {
                tail
            }));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Stops a running Android emulator via `adb -s <serial> emu kill`.
pub fn stop_emulator(serial: &str, sdk_root: Option<&Path>) -> IdeResult<()> {
    let adb = sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| IdeError::unavailable("adb was not found"))?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "emu", "kill"]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    if out.success { Ok(()) } else { Err(IdeError::unavailable(format!("adb emu kill failed: {}", out.stderr.trim()))) }
}

/// Reads key runtime properties of a connected device with a single `adb shell getprop` call.
pub fn device_props(serial: &str, sdk_root: Option<&Path>) -> IdeResult<AndroidDeviceProps> {
    let adb = sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| IdeError::unavailable("adb was not found"))?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "getprop"]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    if !out.success {
        return Err(IdeError::unavailable(format!("adb shell getprop failed: {}", out.stderr.trim())));
    }
    Ok(parse_getprop(&out.stdout))
}

/// Parses `[key]: [value]` output of `adb shell getprop`.
pub fn parse_getprop(output: &str) -> AndroidDeviceProps {
    let mut props = AndroidDeviceProps::default();
    for line in output.lines() {
        let Some((k, v)) = line.split_once("]: [") else { continue };
        let key = k.trim().strip_prefix('[').unwrap_or(k.trim());
        let val = v.trim().strip_suffix(']').unwrap_or(v.trim());
        if val.is_empty() {
            continue;
        }
        match key {
            "ro.build.version.release" => props.release = Some(val.to_owned()),
            "ro.build.version.sdk" => props.sdk_int = val.parse().ok(),
            "ro.product.cpu.abi" => props.abi = Some(val.to_owned()),
            "ro.boot.qemu.avd_name" | "ro.kernel.qemu.avd_name" if props.avd_name.is_none() => {
                props.avd_name = Some(val.to_owned());
            }
            _ => {}
        }
    }
    props
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_avds_from_ini_and_config() {
        let dir = tempfile::tempdir().unwrap();
        let avd_dir = dir.path();
        std::fs::create_dir_all(avd_dir.join("Pixel_9.avd")).unwrap();
        std::fs::write(
            avd_dir.join("Pixel_9.ini"),
            format!("avd.ini.encoding=UTF-8\npath={}\ntarget=android-36\n", avd_dir.join("Pixel_9.avd").display()),
        )
        .unwrap();
        std::fs::write(
            avd_dir.join("Pixel_9.avd/config.ini"),
            "avd.ini.displayname = Pixel 9 API 36\nabi.type = arm64-v8a\nhw.device.name = pixel_9\n",
        )
        .unwrap();

        std::fs::create_dir_all(avd_dir.join("Medium_Phone.avd")).unwrap();
        std::fs::write(avd_dir.join("Medium_Phone.ini"), "path.rel=Medium_Phone.avd\n").unwrap();
        std::fs::write(
            avd_dir.join("Medium_Phone.avd/config.ini"),
            "image.sysdir.1=system-images/android-35/google_apis/arm64-v8a/\nabi.type=arm64-v8a\n",
        )
        .unwrap();

        let avds = list_avds_in(avd_dir);
        assert_eq!(avds.len(), 2);
        assert_eq!(avds[0].name, "Medium_Phone");
        assert_eq!(avds[0].display_name, "Medium Phone");
        assert_eq!(avds[0].api_level.as_deref(), Some("android-35"));
        assert_eq!(avds[1].name, "Pixel_9");
        assert_eq!(avds[1].display_name, "Pixel 9 API 36");
        assert_eq!(avds[1].api_level.as_deref(), Some("android-36"));
        assert_eq!(avds[1].abi.as_deref(), Some("arm64-v8a"));
        assert_eq!(avds[1].device_name.as_deref(), Some("pixel_9"));
    }

    #[test]
    fn parses_getprop_output() {
        let out = "\
[ro.build.version.release]: [16]
[ro.build.version.sdk]: [36]
[ro.product.cpu.abi]: [arm64-v8a]
[ro.boot.qemu.avd_name]: [Pixel_9]
";
        let props = parse_getprop(out);
        assert_eq!(props.release.as_deref(), Some("16"));
        assert_eq!(props.sdk_int, Some(36));
        assert_eq!(props.abi.as_deref(), Some("arm64-v8a"));
        assert_eq!(props.avd_name.as_deref(), Some("Pixel_9"));
    }
}
