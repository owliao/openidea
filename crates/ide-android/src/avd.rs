//! Android Virtual Devices (AVDs) and device control: pure-Rust reading of `~/.android/avd/*.ini`
//! (so listing AVDs takes milliseconds without spawning Java `avdmanager`), plus launching and
//! stopping emulators and reading device properties via `adb`.

use crate::{adb_executable, adb_in_sdk, emulator_executable, emulator_in_sdk, process, resolve_sdk};
use ide_core::process::{own_group, prepare};
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const EMULATOR_STARTUP: Duration = Duration::from_secs(3);
const ADB_QUICK: Duration = Duration::from_secs(15);
const AVDMANAGER_TIMEOUT: Duration = Duration::from_secs(60);

/// An installed Android system image under `<sdk>/system-images/android-*/<tag>/<abi>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidSystemImage {
    /// Package ID passed to `avdmanager create avd --package <id>`.
    pub id: String,
    pub api_level: String,
    pub tag: String,
    pub abi: String,
}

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

fn validate_avd_name(name: &str) -> IdeResult<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(IdeError::invalid("AVD name may contain only letters, digits, '_', '-' and '.'"));
    }
    Ok(trimmed)
}

fn resolve_avd_folder(avd_dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    let ini_path = avd_dir.join(format!("{name}.ini"));
    let folder = std::fs::read_to_string(&ini_path)
        .ok()
        .map(|text| parse_ini(&text))
        .and_then(|ini| ini.get("path").map(PathBuf::from).or_else(|| ini.get("path.rel").map(|rel| avd_dir.join(rel))))
        .unwrap_or_else(|| avd_dir.join(format!("{name}.avd")));
    (ini_path, folder)
}

/// Wipes user data and snapshots of a stopped AVD (`userdata-qemu.img*`, `cache.img*`, `snapshots/`).
pub fn wipe_avd_data(name: &str) -> IdeResult<()> {
    let dir = avd_home_dir().ok_or_else(|| IdeError::unavailable("Could not locate AVD home directory"))?;
    wipe_avd_data_in(&dir, name)
}

pub fn wipe_avd_data_in(avd_dir: &Path, name: &str) -> IdeResult<()> {
    let name = validate_avd_name(name)?;
    let (_, folder) = resolve_avd_folder(avd_dir, name);
    if !folder.is_dir() {
        return Err(IdeError::invalid(format!("AVD '{name}' directory does not exist")));
    }
    let snapshots = folder.join("snapshots");
    if snapshots.is_dir() {
        std::fs::remove_dir_all(&snapshots)?;
    }
    if let Ok(entries) = std::fs::read_dir(&folder) {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            let wipe = s.starts_with("userdata-qemu.img")
                || s.starts_with("cache.img")
                || s.starts_with("encryptionkey.img")
                || s.ends_with(".lock");
            if wipe {
                let p = entry.path();
                if p.is_dir() {
                    let _ = std::fs::remove_dir_all(p);
                } else {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }
    Ok(())
}

/// Deletes an AVD (`<name>.ini` and `<name>.avd/`).
pub fn delete_avd(name: &str) -> IdeResult<()> {
    let dir = avd_home_dir().ok_or_else(|| IdeError::unavailable("Could not locate AVD home directory"))?;
    delete_avd_in(&dir, name)
}

pub fn delete_avd_in(avd_dir: &Path, name: &str) -> IdeResult<()> {
    let name = validate_avd_name(name)?;
    let (ini_path, folder) = resolve_avd_folder(avd_dir, name);
    if !ini_path.is_file() && !folder.is_dir() {
        return Err(IdeError::invalid(format!("AVD '{name}' does not exist")));
    }
    if ini_path.is_file() {
        std::fs::remove_file(&ini_path)?;
    }
    // Only delete the referenced folder when it is a `.avd` directory inside `avd_dir` or clearly named `.avd`.
    if folder.is_dir() && folder.extension().and_then(|e| e.to_str()) == Some("avd") {
        std::fs::remove_dir_all(&folder)?;
    }
    Ok(())
}

/// Returns the `config.ini` path of AVD `name` so the IDE can open it directly in the editor.
pub fn avd_config_path(name: &str) -> IdeResult<PathBuf> {
    let dir = avd_home_dir().ok_or_else(|| IdeError::unavailable("Could not locate AVD home directory"))?;
    avd_config_path_in(&dir, name)
}

pub fn avd_config_path_in(avd_dir: &Path, name: &str) -> IdeResult<PathBuf> {
    let name = validate_avd_name(name)?;
    let (_, folder) = resolve_avd_folder(avd_dir, name);
    let cfg = folder.join("config.ini");
    if !cfg.is_file() {
        return Err(IdeError::not_found(format!("AVD '{name}' config.ini does not exist")));
    }
    Ok(cfg)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> IdeResult<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let fname = entry.file_name();
        let name = fname.to_string_lossy();
        // Skip runtime lock files and heavy snapshot caches when cloning an AVD.
        if name.ends_with(".lock") || name == "snapshots" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&fname);
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if from.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Clones an existing AVD `source_name` to a new AVD `new_name`, rewriting `.ini` and `config.ini` metadata.
pub fn clone_avd(source_name: &str, new_name: &str) -> IdeResult<AndroidAvd> {
    let dir = avd_home_dir().ok_or_else(|| IdeError::unavailable("Could not locate AVD home directory"))?;
    clone_avd_in(&dir, source_name, new_name)
}

pub fn clone_avd_in(avd_dir: &Path, source_name: &str, new_name: &str) -> IdeResult<AndroidAvd> {
    let src_name = validate_avd_name(source_name)?;
    let dst_name = validate_avd_name(new_name)?;
    if src_name == dst_name {
        return Err(IdeError::invalid("New AVD name must be different from the source AVD"));
    }
    let (src_ini, src_folder) = resolve_avd_folder(avd_dir, src_name);
    if !src_ini.is_file() || !src_folder.is_dir() {
        return Err(IdeError::not_found(format!("Source AVD '{src_name}' does not exist")));
    }
    let dst_ini = avd_dir.join(format!("{dst_name}.ini"));
    let dst_folder = avd_dir.join(format!("{dst_name}.avd"));
    if dst_ini.exists() || dst_folder.exists() {
        return Err(IdeError::invalid(format!("AVD '{dst_name}' already exists")));
    }

    copy_dir_recursive(&src_folder, &dst_folder)?;

    let ini_text = std::fs::read_to_string(&src_ini)?;
    let mut new_ini_lines = Vec::new();
    let mut saw_path = false;
    let mut saw_rel = false;
    for line in ini_text.lines() {
        if line.trim_start().starts_with("path=") {
            new_ini_lines.push(format!("path={}", dst_folder.display()));
            saw_path = true;
        } else if line.trim_start().starts_with("path.rel=") {
            new_ini_lines.push(format!("path.rel=avd/{dst_name}.avd"));
            saw_rel = true;
        } else {
            new_ini_lines.push(line.to_owned());
        }
    }
    if !saw_path {
        new_ini_lines.push(format!("path={}", dst_folder.display()));
    }
    if !saw_rel {
        new_ini_lines.push(format!("path.rel=avd/{dst_name}.avd"));
    }
    std::fs::write(&dst_ini, format!("{}\n", new_ini_lines.join("\n")))?;

    let dst_cfg = dst_folder.join("config.ini");
    if dst_cfg.is_file() {
        let cfg_text = std::fs::read_to_string(&dst_cfg)?;
        let display = dst_name.replace('_', " ");
        let mut out_lines = Vec::new();
        let mut saw_display = false;
        let mut saw_id = false;
        for line in cfg_text.lines() {
            if line.trim_start().starts_with("avd.ini.displayname=") {
                out_lines.push(format!("avd.ini.displayname={display}"));
                saw_display = true;
            } else if line.trim_start().starts_with("AvdId=") {
                out_lines.push(format!("AvdId={dst_name}"));
                saw_id = true;
            } else {
                out_lines.push(line.to_owned());
            }
        }
        if !saw_display {
            out_lines.push(format!("avd.ini.displayname={display}"));
        }
        if !saw_id {
            out_lines.push(format!("AvdId={dst_name}"));
        }
        std::fs::write(&dst_cfg, format!("{}\n", out_lines.join("\n")))?;
    }

    list_avds_in(avd_dir)
        .into_iter()
        .find(|a| a.name == dst_name)
        .ok_or_else(|| IdeError::internal("Cloned AVD could not be loaded"))
}

/// Lists installed Android system images under `<sdk>/system-images/`.
pub fn list_system_images(sdk_root: Option<&Path>) -> Vec<AndroidSystemImage> {
    let root = sdk_root.map(Path::to_path_buf).or_else(|| resolve_sdk(None, None).map(|info| PathBuf::from(info.root)));
    let Some(root) = root else { return Vec::new() };
    list_system_images_in(&root)
}

pub fn list_system_images_in(sdk_root: &Path) -> Vec<AndroidSystemImage> {
    let base = sdk_root.join("system-images");
    let Ok(apis) = std::fs::read_dir(&base) else { return Vec::new() };
    let mut out = Vec::new();
    for api_entry in apis.flatten() {
        if !api_entry.path().is_dir() {
            continue;
        }
        let api = api_entry.file_name().to_string_lossy().into_owned();
        if !api.starts_with("android-") {
            continue;
        }
        let Ok(tags) = std::fs::read_dir(api_entry.path()) else { continue };
        for tag_entry in tags.flatten() {
            if !tag_entry.path().is_dir() {
                continue;
            }
            let tag = tag_entry.file_name().to_string_lossy().into_owned();
            let Ok(abis) = std::fs::read_dir(tag_entry.path()) else { continue };
            for abi_entry in abis.flatten() {
                let abi_dir = abi_entry.path();
                if !abi_dir.is_dir() {
                    continue;
                }
                if !abi_dir.join("source.properties").is_file() && !abi_dir.join("system.img").is_file() {
                    continue;
                }
                let abi = abi_entry.file_name().to_string_lossy().into_owned();
                let id = format!("system-images;{api};{tag};{abi}");
                out.push(AndroidSystemImage { id, api_level: api.clone(), tag: tag.clone(), abi });
            }
        }
    }
    out.sort_by(|a, b| b.api_level.cmp(&a.api_level).then_with(|| a.tag.cmp(&b.tag)).then_with(|| a.abi.cmp(&b.abi)));
    out
}

/// Creates a new AVD using the SDK's `avdmanager create avd` CLI.
pub fn create_avd(name: &str, package: &str, device: Option<&str>, sdk_root: Option<&Path>) -> IdeResult<()> {
    let name = validate_avd_name(name)?;
    let package = package.trim();
    if package.is_empty() || package.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(IdeError::invalid("A valid system image package ID is required"));
    }
    let sdk = resolve_sdk(sdk_root, None).ok_or_else(|| {
        IdeError::unavailable("Android SDK not found: configure it in Settings > Languages & Frameworks > Android SDK")
    })?;
    let avdmanager = sdk.avdmanager.ok_or_else(|| {
        IdeError::unavailable(
            "avdmanager was not found in the Android SDK: install Android SDK Command-line Tools (latest)",
        )
    })?;

    let mut cmd = Command::new(&avdmanager);
    cmd.args(["create", "avd", "--force", "--name", name, "--package", package]);
    if let Some(dev) = device.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--device", dev]);
    }
    cmd.env("ANDROID_HOME", &sdk.root).env("ANDROID_SDK_ROOT", &sdk.root);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = prepare(&mut cmd).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"no\n");
    }
    let deadline = Instant::now() + AVDMANAGER_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            let output = child.wait_with_output()?;
            if status.success() {
                return Ok(());
            }
            let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let out_s = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let msg = if !err.is_empty() { err } else { out_s };
            return Err(IdeError::unavailable(if msg.is_empty() {
                format!("avdmanager create avd failed ({status})")
            } else {
                msg
            }));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err(IdeError::unavailable("avdmanager create avd timed out"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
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

    #[test]
    fn wipes_and_deletes_avd_safely() {
        let dir = tempfile::tempdir().unwrap();
        let avd_dir = dir.path();
        let folder = avd_dir.join("Pixel_9.avd");
        std::fs::create_dir_all(folder.join("snapshots/default_boot")).unwrap();
        std::fs::write(avd_dir.join("Pixel_9.ini"), "path.rel=Pixel_9.avd\n").unwrap();
        std::fs::write(folder.join("config.ini"), "abi.type=arm64-v8a\n").unwrap();
        std::fs::write(folder.join("userdata-qemu.img.qcow2"), b"data").unwrap();
        std::fs::write(folder.join("cache.img"), b"cache").unwrap();

        assert!(wipe_avd_data_in(avd_dir, "../escape").is_err());
        wipe_avd_data_in(avd_dir, "Pixel_9").unwrap();
        assert!(folder.join("config.ini").is_file(), "config.ini must be preserved");
        assert!(!folder.join("userdata-qemu.img.qcow2").exists());
        assert!(!folder.join("cache.img").exists());
        assert!(!folder.join("snapshots").exists());

        delete_avd_in(avd_dir, "Pixel_9").unwrap();
        assert!(!avd_dir.join("Pixel_9.ini").exists());
        assert!(!folder.exists());
    }

    #[test]
    fn scans_installed_system_images_descending() {
        let dir = tempfile::tempdir().unwrap();
        let sdk = dir.path();
        for rel in [
            "system-images/android-35/google_apis/arm64-v8a",
            "system-images/android-36/google_apis_playstore/arm64-v8a",
            "system-images/android-34/default/x86_64",
        ] {
            let d = sdk.join(rel);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("source.properties"), "Pkg.Revision=1\n").unwrap();
        }
        let images = list_system_images_in(sdk);
        assert_eq!(
            images.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec![
                "system-images;android-36;google_apis_playstore;arm64-v8a",
                "system-images;android-35;google_apis;arm64-v8a",
                "system-images;android-34;default;x86_64",
            ]
        );
    }

    #[test]
    fn clones_avd_and_resolves_config_path() {
        let dir = tempfile::tempdir().unwrap();
        let avd_dir = dir.path();
        let src_folder = avd_dir.join("Pixel_8.avd");
        std::fs::create_dir_all(&src_folder).unwrap();
        std::fs::write(
            avd_dir.join("Pixel_8.ini"),
            format!("path={}\npath.rel=avd/Pixel_8.avd\ntarget=android-35\n", src_folder.display()),
        )
        .unwrap();
        std::fs::write(
            src_folder.join("config.ini"),
            "AvdId=Pixel_8\navd.ini.displayname=Pixel 8\nabi.type=arm64-v8a\n",
        )
        .unwrap();

        let cfg = avd_config_path_in(avd_dir, "Pixel_8").unwrap();
        assert_eq!(cfg, src_folder.join("config.ini"));

        let cloned = clone_avd_in(avd_dir, "Pixel_8", "Pixel_8_Copy").unwrap();
        assert_eq!(cloned.name, "Pixel_8_Copy");
        assert_eq!(cloned.display_name, "Pixel 8 Copy");
        assert_eq!(cloned.api_level.as_deref(), Some("android-35"));
        assert_eq!(cloned.abi.as_deref(), Some("arm64-v8a"));
        assert!(avd_dir.join("Pixel_8_Copy.avd/config.ini").is_file());
        assert!(clone_avd_in(avd_dir, "Pixel_8", "Pixel_8_Copy").is_err());
    }
}
