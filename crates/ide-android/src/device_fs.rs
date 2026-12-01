//! Device Explorer filesystem operations over `adb` (with optional `run-as <package>` support so
//! developers can browse, pull, edit, and push private `/data/data/<pkg>/` files — including
//! SQLite databases and SharedPreferences — on non-rooted devices).

use crate::{adb_executable, adb_in_sdk, process};
use ide_core::process::prepare;
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const ADB_FS_TIMEOUT: Duration = Duration::from_secs(30);

/// A single entry returned by listing a directory on an Android device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DeviceFileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: String,
    pub permissions: String,
}

fn resolve_adb(sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| IdeError::unavailable("adb was not found: install Android SDK platform-tools"))
}

fn validate_remote_path(path: &str) -> IdeResult<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
        return Err(IdeError::invalid("Invalid device path"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    Ok(if parts.is_empty() { "/".to_owned() } else { format!("/{}", parts.join("/")) })
}

fn validate_package(pkg: &str) -> IdeResult<&str> {
    let trimmed = pkg.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        return Err(IdeError::invalid("Invalid Android package name"));
    }
    Ok(trimmed)
}

/// Maps an absolute path inside `/data/data/<pkg>` (or `/data/user/0/<pkg>`) or a relative path to
/// a clean path relative to the package's data directory for `run-as <pkg>`.
pub fn run_as_relative(remote_path: &str, pkg: &str) -> String {
    let normalized = validate_remote_path(remote_path).unwrap_or_else(|_| "/".to_owned());
    let prefixes = [format!("/data/data/{pkg}"), format!("/data/user/0/{pkg}")];
    for prefix in &prefixes {
        if normalized == *prefix {
            return ".".to_owned();
        }
        if let Some(rest) = normalized.strip_prefix(&format!("{prefix}/")) {
            return if rest.is_empty() { ".".to_owned() } else { rest.to_owned() };
        }
    }
    let stripped = normalized.trim_start_matches('/');
    if stripped.is_empty() { ".".to_owned() } else { stripped.to_owned() }
}

fn join_remote(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{name}") } else { format!("{}/{}", dir.trim_end_matches('/'), name) }
}

/// Parses Android toybox/busybox `ls -la` output into structured entries.
pub fn parse_ls_la(output: &str, parent_dir: &str) -> Vec<DeviceFileEntry> {
    let mut entries = Vec::new();
    for raw in output.lines() {
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with("total ") {
            continue;
        }
        let first = line.as_bytes()[0];
        if !matches!(first, b'-' | b'd' | b'l' | b'c' | b'b' | b'p' | b's') {
            continue;
        }
        // Standard Android toybox `ls -la`:
        //   drwxrwx--x 4 u0_a123 u0_a123 4096 2026-12-01 12:34 databases
        //   -rw------- 1 u0_a123 u0_a123 16384 2026-12-01 12:34 app.db
        //   lrwxrwxrwx 1 root root 21 2026-12-01 00:00 sdcard -> /storage/self/primary
        let mut iter = line.split_whitespace();
        let Some(permissions) = iter.next() else { continue };
        let Some(_links_or_owner) = iter.next() else { continue };
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 7 {
            continue;
        }
        // Find the YYYY-MM-DD date token (robust across varying link-count / owner columns).
        let Some(date_idx) = tokens.iter().enumerate().skip(1).find_map(|(i, t)| {
            (t.len() == 10 && t.as_bytes()[4] == b'-' && t.as_bytes()[7] == b'-' && t.as_bytes()[0].is_ascii_digit())
                .then_some(i)
        }) else {
            continue;
        };
        if date_idx + 2 >= tokens.len() {
            continue;
        }
        let size = date_idx.checked_sub(1).and_then(|i| tokens[i].parse::<u64>().ok()).unwrap_or(0);
        let modified = format!("{} {}", tokens[date_idx], tokens[date_idx + 1]);
        // Locate exact start of filename after the time token so filenames with spaces survive intact.
        let time_token = tokens[date_idx + 1];
        let Some(date_pos) = line.find(tokens[date_idx]) else { continue };
        let after_date = &line[date_pos + tokens[date_idx].len()..];
        let Some(time_rel) = after_date.find(time_token) else { continue };
        let raw_name = after_date[time_rel + time_token.len()..].trim_start();
        if raw_name.is_empty() {
            continue;
        }
        let is_symlink = first == b'l';
        let name = if is_symlink {
            raw_name.split_once(" -> ").map_or(raw_name, |(left, _)| left).to_owned()
        } else {
            raw_name.to_owned()
        };
        if name == "." || name == ".." {
            continue;
        }
        let is_dir = first == b'd' || is_symlink;
        entries.push(DeviceFileEntry {
            path: join_remote(parent_dir, &name),
            name,
            is_dir,
            is_symlink,
            size,
            modified,
            permissions: permissions.to_owned(),
        });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    entries
}

/// Lists directory contents on `serial` (optionally scoped inside `run_as_pkg`'s private data dir).
pub fn device_fs_list(
    serial: &str,
    remote_path: &str,
    run_as_pkg: Option<&str>,
    sdk_root: Option<&Path>,
) -> IdeResult<Vec<DeviceFileEntry>> {
    let normalized = validate_remote_path(remote_path)?;
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell"]);
    if let Some(pkg) = run_as_pkg.map(str::trim).filter(|s| !s.is_empty()) {
        let pkg = validate_package(pkg)?;
        let rel = run_as_relative(&normalized, pkg);
        cmd.args(["run-as", pkg, "ls", "-la", "--", &rel]);
    } else {
        cmd.args(["ls", "-la", "--", &normalized]);
    }
    let out = process::run(cmd, ADB_FS_TIMEOUT, None)?;
    if !out.success && out.stdout.trim().is_empty() {
        let msg = out.stderr.trim();
        let detail = if msg.is_empty() { out.stdout.trim() } else { msg };
        return Err(IdeError::unavailable(if detail.is_empty() {
            format!("Could not list {normalized}")
        } else {
            detail.to_owned()
        }));
    }
    // `run-as` prints errors on stdout when package is not debuggable or does not exist.
    let first_line = out.stdout.lines().next().unwrap_or("").trim();
    if first_line.starts_with("run-as:") || first_line.contains("Permission denied") {
        return Err(IdeError::unavailable(first_line.to_owned()));
    }
    Ok(parse_ls_la(&out.stdout, &normalized))
}

/// Pulls a file from `serial` to `local_path` (or a cache file under temp when `None`), returning
/// the destination path.
pub fn device_fs_pull(
    serial: &str,
    remote_path: &str,
    local_path: Option<&Path>,
    run_as_pkg: Option<&str>,
    sdk_root: Option<&Path>,
) -> IdeResult<PathBuf> {
    let normalized = validate_remote_path(remote_path)?;
    let basename = normalized.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("device-file");
    let dest = match local_path {
        Some(p) => p.to_path_buf(),
        None => {
            let safe_serial: String = serial.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            let dir = std::env::temp_dir().join("openidea-android-fs").join(safe_serial);
            std::fs::create_dir_all(&dir)?;
            dir.join(basename)
        }
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let adb = resolve_adb(sdk_root)?;
    if let Some(pkg) = run_as_pkg.map(str::trim).filter(|s| !s.is_empty()) {
        let pkg = validate_package(pkg)?;
        let rel = run_as_relative(&normalized, pkg);
        let mut cmd = Command::new(adb);
        cmd.args(["-s", serial, "exec-out", "run-as", pkg, "cat", "--", &rel]);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = prepare(&mut cmd).output()?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(IdeError::unavailable(if err.is_empty() {
                format!("Failed to pull {normalized}")
            } else {
                err
            }));
        }
        std::fs::write(&dest, &output.stdout)?;
        return Ok(dest);
    }

    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "pull", &normalized]).arg(&dest);
    let out = process::run(cmd, ADB_FS_TIMEOUT, None)?;
    if !out.success {
        let msg = if !out.stderr.trim().is_empty() { out.stderr.trim() } else { out.stdout.trim() };
        return Err(IdeError::unavailable(if msg.is_empty() {
            format!("adb pull failed for {normalized}")
        } else {
            msg.to_owned()
        }));
    }
    Ok(dest)
}

/// Pushes a local file to `remote_path` on `serial` (supports `run-as` private directories).
pub fn device_fs_push(
    serial: &str,
    local_path: &Path,
    remote_path: &str,
    run_as_pkg: Option<&str>,
    sdk_root: Option<&Path>,
) -> IdeResult<()> {
    if !local_path.is_file() {
        return Err(IdeError::invalid(format!("Local file does not exist: {}", local_path.display())));
    }
    let normalized = validate_remote_path(remote_path)?;
    let adb = resolve_adb(sdk_root)?;
    if let Some(pkg) = run_as_pkg.map(str::trim).filter(|s| !s.is_empty()) {
        let pkg = validate_package(pkg)?;
        let rel = run_as_relative(&normalized, pkg);
        let data = std::fs::read(local_path)?;
        let mut cmd = Command::new(adb);
        cmd.args(["-s", serial, "shell", "run-as", pkg, "sh", "-c", "cat > \"$1\"", "_", &rel]);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = prepare(&mut cmd).spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&data)?;
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(IdeError::unavailable(if err.is_empty() {
                format!("Failed to push to {normalized}")
            } else {
                err
            }));
        }
        return Ok(());
    }

    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "push"]).arg(local_path).arg(&normalized);
    let out = process::run(cmd, ADB_FS_TIMEOUT, None)?;
    if !out.success {
        let msg = if !out.stderr.trim().is_empty() { out.stderr.trim() } else { out.stdout.trim() };
        return Err(IdeError::unavailable(if msg.is_empty() {
            format!("adb push failed for {normalized}")
        } else {
            msg.to_owned()
        }));
    }
    Ok(())
}

/// Creates a directory on `serial` (`mkdir -p`).
pub fn device_fs_mkdir(
    serial: &str,
    remote_path: &str,
    run_as_pkg: Option<&str>,
    sdk_root: Option<&Path>,
) -> IdeResult<()> {
    let normalized = validate_remote_path(remote_path)?;
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell"]);
    if let Some(pkg) = run_as_pkg.map(str::trim).filter(|s| !s.is_empty()) {
        let pkg = validate_package(pkg)?;
        let rel = run_as_relative(&normalized, pkg);
        cmd.args(["run-as", pkg, "mkdir", "-p", "--", &rel]);
    } else {
        cmd.args(["mkdir", "-p", "--", &normalized]);
    }
    let out = process::run(cmd, ADB_FS_TIMEOUT, None)?;
    if !out.success {
        return Err(IdeError::unavailable(format!("mkdir failed: {}", out.stderr.trim())));
    }
    Ok(())
}

/// Renames or moves a file or directory on `serial` (`mv`).
pub fn device_fs_rename(
    serial: &str,
    old_path: &str,
    new_path: &str,
    run_as_pkg: Option<&str>,
    sdk_root: Option<&Path>,
) -> IdeResult<()> {
    let old_norm = validate_remote_path(old_path)?;
    let new_norm = validate_remote_path(new_path)?;
    if old_norm == "/" || new_norm == "/" {
        return Err(IdeError::invalid("Refusing to rename device root '/'"));
    }
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell"]);
    if let Some(pkg) = run_as_pkg.map(str::trim).filter(|s| !s.is_empty()) {
        let pkg = validate_package(pkg)?;
        let old_rel = run_as_relative(&old_norm, pkg);
        let new_rel = run_as_relative(&new_norm, pkg);
        if old_rel == "." || new_rel == "." {
            return Err(IdeError::invalid("Refusing to rename package data root"));
        }
        cmd.args(["run-as", pkg, "mv", "--", &old_rel, &new_rel]);
    } else {
        cmd.args(["mv", "--", &old_norm, &new_norm]);
    }
    let out = process::run(cmd, ADB_FS_TIMEOUT, None)?;
    if !out.success {
        return Err(IdeError::unavailable(format!("mv failed: {}", out.stderr.trim())));
    }
    Ok(())
}

/// Deletes a file or directory on `serial` (`rm -rf`), refusing root paths.
pub fn device_fs_delete(
    serial: &str,
    remote_path: &str,
    run_as_pkg: Option<&str>,
    sdk_root: Option<&Path>,
) -> IdeResult<()> {
    let normalized = validate_remote_path(remote_path)?;
    if normalized == "/" {
        return Err(IdeError::invalid("Refusing to delete device root '/'"));
    }
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell"]);
    if let Some(pkg) = run_as_pkg.map(str::trim).filter(|s| !s.is_empty()) {
        let pkg = validate_package(pkg)?;
        let rel = run_as_relative(&normalized, pkg);
        if rel == "." || rel.is_empty() {
            return Err(IdeError::invalid("Refusing to delete package data root"));
        }
        cmd.args(["run-as", pkg, "rm", "-rf", "--", &rel]);
    } else {
        cmd.args(["rm", "-rf", "--", &normalized]);
    }
    let out = process::run(cmd, ADB_FS_TIMEOUT, None)?;
    if !out.success {
        return Err(IdeError::unavailable(format!("rm failed: {}", out.stderr.trim())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_android_ls_la_entries_and_sorts_dirs_first() {
        let sample = "\
total 24
drwxrwx--x 4 u0_a123 u0_a123  4096 2026-12-01 12:34 .
drwxrwx--x 6 u0_a123 u0_a123  4096 2026-12-01 12:30 ..
-rw------- 1 u0_a123 u0_a123 16384 2026-12-01 12:35 my app.db
drwxrwx--x 2 u0_a123 u0_a123  4096 2026-12-01 12:34 databases
lrwxrwxrwx 1 root    root       21 2026-12-01 00:00 sdcard -> /storage/self/primary
";
        let entries = parse_ls_la(sample, "/data/data/com.example");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "databases");
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].path, "/data/data/com.example/databases");
        assert_eq!(entries[1].name, "sdcard");
        assert!(entries[1].is_symlink);
        assert_eq!(entries[2].name, "my app.db");
        assert!(!entries[2].is_dir);
        assert_eq!(entries[2].size, 16384);
    }

    #[test]
    fn resolves_run_as_relative_paths_and_rejects_bad_inputs() {
        assert_eq!(run_as_relative("/data/data/com.example", "com.example"), ".");
        assert_eq!(run_as_relative("/data/data/com.example/databases/app.db", "com.example"), "databases/app.db");
        assert_eq!(run_as_relative("/data/user/0/com.example/shared_prefs", "com.example"), "shared_prefs");
        assert!(validate_package("com.example.app").is_ok());
        assert!(validate_package("com.example; rm -rf /").is_err());
        assert!(device_fs_delete("emulator-5554", "/", None, None).is_err());
    }
}
