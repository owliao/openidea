//! Android SDK discovery and inspection: `local.properties`, `ANDROID_HOME` /
//! `ANDROID_SDK_ROOT`, platform defaults, and the tools and platforms installed inside an SDK.
//!
//! Everything here reads the filesystem directly and spawns no subprocesses, so opening Settings
//! or validating a chosen SDK path returns in milliseconds.

use serde::{Deserialize, Serialize};
use specta::Type;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Where an Android SDK root was discovered from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AndroidSdkSource {
    /// Configured explicitly in Settings › Languages & Frameworks › Android SDK.
    Setting,
    /// `sdk.dir` in the project's `local.properties`.
    LocalProperties,
    /// `ANDROID_HOME` or `ANDROID_SDK_ROOT`.
    Environment,
    /// Standard per-platform install location (`~/Library/Android/sdk`, `~/Android/Sdk`, …).
    DefaultLocation,
}

/// Tools and installed packages found inside an Android SDK directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidSdkInfo {
    /// Resolved SDK root directory.
    pub root: String,
    pub source: AndroidSdkSource,
    /// `platform-tools/adb` when present.
    pub adb: Option<String>,
    /// `emulator/emulator` when present.
    pub emulator: Option<String>,
    /// `cmdline-tools/*/bin/sdkmanager` (or legacy `tools/bin/sdkmanager`) when present.
    pub sdkmanager: Option<String>,
    /// `cmdline-tools/*/bin/avdmanager` (or legacy `tools/bin/avdmanager`) when present.
    pub avdmanager: Option<String>,
    /// Installed `platforms/*` directories, newest API level first (e.g. `android-36`, `android-35`).
    pub platforms: Vec<String>,
    /// Installed `build-tools/*` versions, newest first (e.g. `36.0.0`, `35.0.0`).
    pub build_tools: Vec<String>,
    /// Installed `ndk/*` versions, newest first (e.g. `27.2.12479018`).
    pub ndk_versions: Vec<String>,
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

fn cmdline_script_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.bat") } else { name.to_owned() }
}

/// Platform default SDK install locations, independent of environment variables.
pub(crate) fn default_sdk_locations() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    if let Some(home) = home.filter(|_| !cfg!(windows)) {
        roots.push(home.join("Library/Android/sdk"));
        roots.push(home.join("Android/Sdk"));
    }
    if cfg!(windows)
        && let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    {
        roots.push(local.join("Android/Sdk"));
    }
    if !cfg!(windows) {
        roots.push(PathBuf::from("/opt/android-sdk"));
        roots.push(PathBuf::from("/usr/lib/android-sdk"));
    }
    roots
}

/// Android SDK locations from the environment, then the usual per-platform installs
/// (a GUI app on macOS does not see a shell's `ANDROID_HOME`).
pub(crate) fn env_and_default_sdk_roots() -> Vec<(PathBuf, AndroidSdkSource)> {
    let mut roots: Vec<(PathBuf, AndroidSdkSource)> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(std::env::var_os)
        .filter(|v| !v.is_empty())
        .map(|v| (PathBuf::from(v), AndroidSdkSource::Environment))
        .collect();
    roots.extend(default_sdk_locations().into_iter().map(|p| (p, AndroidSdkSource::DefaultLocation)));
    roots
}

/// Parses `sdk.dir` from `project_root/local.properties` (handling Java `.properties` escapes).
pub fn read_local_properties_sdk(project_root: &Path) -> Option<PathBuf> {
    let content = std::fs::read_to_string(project_root.join("local.properties")).ok()?;
    parse_local_properties_sdk(&content).map(|raw| {
        let path = PathBuf::from(raw);
        if path.is_absolute() { path } else { project_root.join(path) }
    })
}

fn parse_local_properties_sdk(content: &str) -> Option<String> {
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let Some((key, value)) = split_property(line) else { continue };
        if key == "sdk.dir" {
            let unescaped = unescape_property_value(value.trim());
            if !unescaped.is_empty() {
                return Some(unescaped);
            }
        }
    }
    None
}

fn split_property(line: &str) -> Option<(&str, &str)> {
    let sep = line.find(['=', ':'])?;
    let key = line[..sep].trim();
    let value = &line[sep + 1..];
    Some((key, value))
}

fn unescape_property_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('f') => out.push('\u{000C}'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether `path` looks like an Android SDK root directory.
pub fn is_android_sdk_dir(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    ["platform-tools", "platforms", "build-tools", "cmdline-tools", "emulator"]
        .iter()
        .any(|dir| path.join(dir).is_dir())
        || path.join("tools/bin").is_dir()
}

/// `platform-tools/adb` inside `sdk_root`, when present.
pub fn adb_in_sdk(sdk_root: &Path) -> Option<PathBuf> {
    let path = sdk_root.join("platform-tools").join(exe_name("adb"));
    path.is_file().then_some(path)
}

/// `emulator/emulator` inside `sdk_root`, when present.
pub fn emulator_in_sdk(sdk_root: &Path) -> Option<PathBuf> {
    let path = sdk_root.join("emulator").join(exe_name("emulator"));
    path.is_file().then_some(path)
}

/// Locates a tool under `cmdline-tools/latest/bin`, then the newest `cmdline-tools/<ver>/bin`,
/// falling back to legacy `tools/bin`.
pub fn cmdline_tool_in_sdk(sdk_root: &Path, name: &str) -> Option<PathBuf> {
    let script = cmdline_script_name(name);
    let latest = sdk_root.join("cmdline-tools/latest/bin").join(&script);
    if latest.is_file() {
        return Some(latest);
    }
    if let Ok(entries) = std::fs::read_dir(sdk_root.join("cmdline-tools")) {
        let mut versions: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let dir_name = e.file_name().to_str()?.to_owned();
                let candidate = e.path().join("bin").join(&script);
                candidate.is_file().then_some((dir_name, candidate))
            })
            .collect();
        versions.sort_by(|(a, _), (b, _)| cmp_version_desc(a, b));
        if let Some((_, found)) = versions.into_iter().next() {
            return Some(found);
        }
    }
    let legacy = sdk_root.join("tools/bin").join(&script);
    legacy.is_file().then_some(legacy)
}

fn list_subdirs_sorted(parent: &Path, cmp: fn(&str, &str) -> Ordering) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(parent) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort_by(|a, b| cmp(a, b));
    names
}

fn cmp_platform_desc(a: &str, b: &str) -> Ordering {
    let api_parts = |s: &str| -> Option<Vec<u32>> {
        let rest = s.strip_prefix("android-")?.split('-').next()?;
        let nums: Option<Vec<u32>> = rest.split('.').map(|p| p.parse::<u32>().ok()).collect();
        nums.filter(|v| !v.is_empty())
    };
    match (api_parts(a), api_parts(b)) {
        (Some(na), Some(nb)) => nb.cmp(&na).then_with(|| b.cmp(a)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => b.cmp(a),
    }
}

fn cmp_version_desc(a: &str, b: &str) -> Ordering {
    let parts = |s: &str| -> Vec<u32> { s.split(['.', '-', '_']).filter_map(|p| p.parse::<u32>().ok()).collect() };
    parts(b).cmp(&parts(a)).then_with(|| b.cmp(a))
}

/// Inspects an Android SDK directory, returning `None` when `path` is not a valid SDK root.
pub fn inspect_sdk_at(path: &Path, source: AndroidSdkSource) -> Option<AndroidSdkInfo> {
    if !is_android_sdk_dir(path) {
        return None;
    }
    let to_str = |p: PathBuf| p.to_string_lossy().into_owned();
    Some(AndroidSdkInfo {
        root: path.to_string_lossy().into_owned(),
        source,
        adb: adb_in_sdk(path).map(to_str),
        emulator: emulator_in_sdk(path).map(to_str),
        sdkmanager: cmdline_tool_in_sdk(path, "sdkmanager").map(to_str),
        avdmanager: cmdline_tool_in_sdk(path, "avdmanager").map(to_str),
        platforms: list_subdirs_sorted(&path.join("platforms"), cmp_platform_desc),
        build_tools: list_subdirs_sorted(&path.join("build-tools"), cmp_version_desc),
        ndk_versions: list_subdirs_sorted(&path.join("ndk"), cmp_version_desc),
    })
}

/// Valid Android SDK roots found on the machine, highest priority first and deduplicated.
pub fn discover_sdks(project_root: Option<&Path>) -> Vec<(PathBuf, AndroidSdkSource)> {
    let mut candidates = Vec::new();
    if let Some(root) = project_root
        && let Some(local) = read_local_properties_sdk(root)
    {
        candidates.push((local, AndroidSdkSource::LocalProperties));
    }
    candidates.extend(env_and_default_sdk_roots());

    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|(path, _)| is_android_sdk_dir(path))
        .filter(|(path, _)| seen.insert(dunce::canonicalize(path).unwrap_or_else(|_| path.clone())))
        .collect()
}

/// Resolves the Android SDK to use: an explicit configured path (returning `None` if it is not a
/// valid Android SDK), else the first discovered SDK (`local.properties`, env, or default location).
pub fn resolve_sdk(explicit: Option<&Path>, project_root: Option<&Path>) -> Option<AndroidSdkInfo> {
    if let Some(path) = explicit {
        return inspect_sdk_at(path, AndroidSdkSource::Setting);
    }
    discover_sdks(project_root).into_iter().find_map(|(path, source)| inspect_sdk_at(&path, source))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, "").unwrap();
    }

    #[test]
    fn parses_local_properties_on_unix_and_windows() {
        let unix = "# generated by Android Studio\nsdk.dir=/Users/dev/Library/Android/sdk\n";
        assert_eq!(parse_local_properties_sdk(unix).as_deref(), Some("/Users/dev/Library/Android/sdk"));

        let win = "! comment\nsdk.dir=C\\:\\\\Users\\\\dev\\\\AppData\\\\Local\\\\Android\\\\Sdk\n";
        assert_eq!(parse_local_properties_sdk(win).as_deref(), Some(r"C:\Users\dev\AppData\Local\Android\Sdk"));

        assert_eq!(parse_local_properties_sdk("# no sdk.dir here\nndk.dir=/tmp/ndk\n"), None);
    }

    #[test]
    fn inspects_sdk_tools_platforms_and_versions_in_descending_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        touch(&root.join("platform-tools").join(exe_name("adb")));
        touch(&root.join("emulator").join(exe_name("emulator")));
        touch(&root.join("cmdline-tools/12.0/bin").join(cmdline_script_name("sdkmanager")));
        touch(&root.join("cmdline-tools/16.0/bin").join(cmdline_script_name("sdkmanager")));
        touch(&root.join("cmdline-tools/16.0/bin").join(cmdline_script_name("avdmanager")));
        std::fs::create_dir_all(root.join("platforms/android-9")).unwrap();
        std::fs::create_dir_all(root.join("platforms/android-37.0")).unwrap();
        std::fs::create_dir_all(root.join("platforms/android-36.1")).unwrap();
        std::fs::create_dir_all(root.join("platforms/android-36")).unwrap();
        std::fs::create_dir_all(root.join("platforms/android-35")).unwrap();
        std::fs::create_dir_all(root.join("platforms/android-34")).unwrap();
        std::fs::create_dir_all(root.join("build-tools/34.0.0")).unwrap();
        std::fs::create_dir_all(root.join("build-tools/35.0.1")).unwrap();
        std::fs::create_dir_all(root.join("build-tools/9.0.0")).unwrap();
        std::fs::create_dir_all(root.join("ndk/26.3.11579264")).unwrap();
        std::fs::create_dir_all(root.join("ndk/27.2.12479018")).unwrap();

        let info = inspect_sdk_at(root, AndroidSdkSource::Setting).expect("valid sdk");
        assert_eq!(info.source, AndroidSdkSource::Setting);
        assert!(info.adb.is_some());
        assert!(info.emulator.is_some());
        assert!(info.sdkmanager.as_deref().unwrap().contains("16.0"));
        assert!(info.avdmanager.as_deref().unwrap().contains("16.0"));
        assert_eq!(
            info.platforms,
            vec!["android-37.0", "android-36.1", "android-36", "android-35", "android-34", "android-9"]
        );
        assert_eq!(info.build_tools, vec!["35.0.1", "34.0.0", "9.0.0"]);
        assert_eq!(info.ndk_versions, vec!["27.2.12479018", "26.3.11579264"]);
    }

    #[test]
    fn prefers_cmdline_tools_latest_over_numbered_versions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        touch(&root.join("cmdline-tools/latest/bin").join(cmdline_script_name("sdkmanager")));
        touch(&root.join("cmdline-tools/99.0/bin").join(cmdline_script_name("sdkmanager")));

        let info = inspect_sdk_at(root, AndroidSdkSource::DefaultLocation).expect("valid sdk");
        assert!(info.sdkmanager.as_deref().unwrap().contains("latest"));
    }

    #[test]
    fn rejects_empty_or_nonexistent_directories() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(inspect_sdk_at(dir.path(), AndroidSdkSource::Setting), None);
        assert_eq!(inspect_sdk_at(&dir.path().join("missing"), AndroidSdkSource::Setting), None);
    }

    #[test]
    fn resolve_sdk_reads_project_local_properties_when_explicit_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let sdk_dir = dir.path().join("my-sdk");
        let project_dir = dir.path().join("app");
        std::fs::create_dir_all(sdk_dir.join("platform-tools")).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        let escaped = sdk_dir.to_string_lossy().replace('\\', "\\\\").replace(':', "\\:");
        std::fs::write(project_dir.join("local.properties"), format!("sdk.dir={escaped}\n")).unwrap();

        let info = resolve_sdk(None, Some(&project_dir)).expect("resolved from local.properties");
        assert_eq!(info.source, AndroidSdkSource::LocalProperties);
        assert_eq!(PathBuf::from(info.root), sdk_dir);
    }
}
