//! Wireless ADB pairing/connection and device quick controls (screenshot, dark mode, layout bounds,
//! hardware key events). Every external invocation passes independent arguments — never a shell
//! command string.

use crate::{adb_executable, adb_in_sdk, process};
use ide_core::process::prepare;
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ADB_QUICK: Duration = Duration::from_secs(20);
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// A quick control action executed on a connected Android device via `adb shell`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AndroidQuickControl {
    DarkMode { enabled: bool },
    LayoutBounds { enabled: bool },
    KeyEvent { keycode: u32 },
}

fn resolve_adb(sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| IdeError::unavailable("adb was not found: install Android SDK platform-tools"))
}

fn validate_host_port(host_port: &str) -> IdeResult<&str> {
    let trimmed = host_port.trim();
    if trimmed.is_empty() || !trimmed.contains(':') || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(IdeError::invalid("Expected host:port (for example 192.168.1.10:37123)"));
    }
    Ok(trimmed)
}

/// Pairs with an Android 11+ device over Wi-Fi (`adb pair <host:port> <code>`).
pub fn adb_pair(host_port: &str, code: &str, sdk_root: Option<&Path>) -> IdeResult<String> {
    let host_port = validate_host_port(host_port)?;
    let code = code.trim();
    if code.is_empty() || code.chars().any(|c| !c.is_ascii_digit()) {
        return Err(IdeError::invalid("Pairing code must contain digits only"));
    }
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["pair", host_port, code]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_owned();
    if !out.success || combined.to_ascii_lowercase().contains("failed") {
        return Err(IdeError::unavailable(if combined.is_empty() { "adb pair failed".to_owned() } else { combined }));
    }
    Ok(combined)
}

/// Connects to a networked Android device (`adb connect <host:port>`).
pub fn adb_connect(host_port: &str, sdk_root: Option<&Path>) -> IdeResult<String> {
    let host_port = validate_host_port(host_port)?;
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["connect", host_port]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_owned();
    let lower = combined.to_ascii_lowercase();
    if !out.success || lower.contains("unable to connect") || lower.contains("failed") || lower.contains("cannot") {
        return Err(IdeError::unavailable(if combined.is_empty() {
            "adb connect failed".to_owned()
        } else {
            combined
        }));
    }
    Ok(combined)
}

/// Disconnects a networked Android device (`adb disconnect <host:port>`).
pub fn adb_disconnect(host_port: &str, sdk_root: Option<&Path>) -> IdeResult<String> {
    let host_port = validate_host_port(host_port)?;
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["disconnect", host_port]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_owned();
    if !out.success {
        return Err(IdeError::unavailable(if combined.is_empty() {
            "adb disconnect failed".to_owned()
        } else {
            combined
        }));
    }
    Ok(combined)
}

/// Captures a PNG screenshot from `serial` via `adb -s <serial> exec-out screencap -p` and saves
/// it to `dest_path` (or a timestamped file under the system temp directory).
pub fn adb_screencap(serial: &str, dest_path: Option<&Path>, sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "exec-out", "screencap", "-p"]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = prepare(&mut cmd).output()?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(IdeError::unavailable(if err.is_empty() {
            format!("adb screencap failed ({})", output.status)
        } else {
            err
        }));
    }
    if !output.stdout.starts_with(PNG_MAGIC) {
        return Err(IdeError::unavailable("Device did not return a valid PNG screenshot"));
    }
    let path = match dest_path {
        Some(p) => p.to_path_buf(),
        None => {
            let safe_serial: String = serial.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            std::env::temp_dir().join(format!("openidea-android-{safe_serial}-{ts}.png"))
        }
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, &output.stdout)?;
    Ok(path)
}

/// Executes a quick device control command (dark mode, layout bounds, hardware key event).
pub fn adb_quick_control(serial: &str, control: AndroidQuickControl, sdk_root: Option<&Path>) -> IdeResult<()> {
    let adb = resolve_adb(sdk_root)?;
    match control {
        AndroidQuickControl::DarkMode { enabled } => {
            let mode = if enabled { "yes" } else { "no" };
            let mut cmd = Command::new(&adb);
            cmd.args(["-s", serial, "shell", "cmd", "uimode", "night", mode]);
            let out = process::run(cmd, ADB_QUICK, None)?;
            if !out.success {
                return Err(IdeError::unavailable(format!("Failed to toggle dark mode: {}", out.stderr.trim())));
            }
        }
        AndroidQuickControl::LayoutBounds { enabled } => {
            let value = if enabled { "true" } else { "false" };
            let mut cmd = Command::new(&adb);
            cmd.args(["-s", serial, "shell", "setprop", "debug.layout", value]);
            let out = process::run(cmd, ADB_QUICK, None)?;
            if !out.success {
                return Err(IdeError::unavailable(format!("Failed to toggle layout bounds: {}", out.stderr.trim())));
            }
            // SYSPROPS_TRANSACTION pokes Android windows to re-read `debug.layout` immediately.
            let mut poke = Command::new(&adb);
            poke.args(["-s", serial, "shell", "service", "call", "activity", "1599295570"]);
            let _ = process::run(poke, ADB_QUICK, None);
        }
        AndroidQuickControl::KeyEvent { keycode } => {
            let code = keycode.to_string();
            let mut cmd = Command::new(&adb);
            cmd.args(["-s", serial, "shell", "input", "keyevent", &code]);
            let out = process::run(cmd, ADB_QUICK, None)?;
            if !out.success {
                return Err(IdeError::unavailable(format!("Failed to send keyevent {keycode}: {}", out.stderr.trim())));
            }
        }
    }
    Ok(())
}

/// Dumps a Java/ART heap snapshot (`.hprof`) for `process` (PID or package name) on `serial`,
/// pulls it locally to a temporary `.hprof` file, and cleans up the device temp file.
pub fn adb_dump_heap(serial: &str, process: &str, sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    let process = process.trim();
    if process.is_empty() || process.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(IdeError::invalid("Invalid Android process PID or package name"));
    }
    let adb = resolve_adb(sdk_root)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let remote = format!("/data/local/tmp/openidea_heap_{ts}.hprof");

    let mut dump = Command::new(&adb);
    dump.args(["-s", serial, "shell", "am", "dumpheap", process, &remote]);
    let out = process::run(dump, Duration::from_secs(30), None)?;
    if !out.success {
        let msg = if !out.stderr.trim().is_empty() { out.stderr.trim() } else { out.stdout.trim() };
        return Err(IdeError::unavailable(if msg.is_empty() {
            format!("am dumpheap failed for {process}")
        } else {
            msg.to_owned()
        }));
    }

    // `am dumpheap` writes asynchronously on Android: poll until file size stabilizes (>0 bytes).
    let mut prev_size = 0u64;
    let mut stable_ticks = 0u32;
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(250));
        let mut stat = Command::new(&adb);
        stat.args(["-s", serial, "shell", "stat", "-c", "%s", &remote]);
        if let Ok(s_out) = process::run(stat, Duration::from_secs(5), None)
            && let Ok(sz) = s_out.stdout.trim().parse::<u64>()
            && sz > 0
        {
            if sz == prev_size {
                stable_ticks += 1;
                if stable_ticks >= 2 {
                    break;
                }
            } else {
                prev_size = sz;
                stable_ticks = 0;
            }
        }
    }

    let safe_proc: String = process.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let dest = std::env::temp_dir().join(format!("openidea-android-{safe_proc}-{ts}.hprof"));
    let mut pull = Command::new(&adb);
    pull.args(["-s", serial, "pull", &remote]).arg(&dest);
    let pull_out = process::run(pull, Duration::from_secs(60), None)?;

    let mut rm = Command::new(&adb);
    rm.args(["-s", serial, "shell", "rm", "-f", &remote]);
    let _ = process::run(rm, Duration::from_secs(5), None);

    if !pull_out.success || !dest.is_file() {
        let msg = if !pull_out.stderr.trim().is_empty() { pull_out.stderr.trim() } else { pull_out.stdout.trim() };
        return Err(IdeError::unavailable(if msg.is_empty() {
            "Failed to pull heap dump from device".to_owned()
        } else {
            msg.to_owned()
        }));
    }
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_host_port_and_pairing_code() {
        assert!(validate_host_port("192.168.1.5:37123").is_ok());
        assert!(validate_host_port("localhost:5555").is_ok());
        assert!(validate_host_port("no-port").is_err());
        assert!(validate_host_port("192.168.1.5:5555 && rm -rf /").is_err());
        assert!(adb_pair("192.168.1.5:37123", "abc123", None).is_err());
    }
}
