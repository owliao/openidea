//! Wireless ADB pairing/connection and device quick controls (screenshot, dark mode, layout bounds,
//! hardware key events). Every external invocation passes independent arguments — never a shell
//! command string.

use crate::{AndroidDevice, LogcatLevel, LogcatLine, adb_executable, adb_in_sdk, parse_devices, parse_line, process};
use ide_core::process::prepare;
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ADB_QUICK: Duration = Duration::from_secs(20);
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

struct ActiveScreenRecord {
    child: Child,
    remote_path: String,
    adb: PathBuf,
}

static SCREEN_RECORDS: LazyLock<Mutex<HashMap<String, ActiveScreenRecord>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// One discovered ADB wireless mDNS service (`adb mdns services`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidMdnsService {
    pub name: String,
    pub service_type: String,
    pub address: String,
}

/// A quick control action executed on a connected Android device via `adb shell`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AndroidQuickControl {
    DarkMode { enabled: bool },
    LayoutBounds { enabled: bool },
    KeyEvent { keycode: u32 },
    FontScale { scale: String },
    Rotate { rotation: u8 },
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
            if sdk_root.is_none() && crate::input_session::try_send_keyevent_fast(serial, keycode) {
                return Ok(());
            }
            if sdk_root.is_none()
                && let Ok(Some(out)) =
                    crate::mirror::adb_exec_fast_text(serial, &format!("input keyevent {keycode}"), ADB_QUICK)
                && out.trim().is_empty()
            {
                crate::notify_mirror_activity(serial);
                return Ok(());
            }
            let code = keycode.to_string();
            let mut cmd = Command::new(&adb);
            cmd.args(["-s", serial, "shell", "input", "keyevent", &code]);
            let out = process::run(cmd, ADB_QUICK, None)?;
            if !out.success {
                return Err(IdeError::unavailable(format!("Failed to send keyevent {keycode}: {}", out.stderr.trim())));
            }
        }
        AndroidQuickControl::FontScale { scale } => {
            let scale = validate_font_scale(&scale)?;
            let mut cmd = Command::new(&adb);
            cmd.args(["-s", serial, "shell", "settings", "put", "system", "font_scale", scale]);
            let out = process::run(cmd, ADB_QUICK, None)?;
            if !out.success {
                return Err(IdeError::unavailable(format!("Failed to set font scale: {}", out.stderr.trim())));
            }
        }
        AndroidQuickControl::Rotate { rotation } => {
            if rotation > 3 {
                return Err(IdeError::invalid("Screen rotation must be 0, 1, 2, or 3"));
            }
            let rot = rotation.to_string();
            let mut lock = Command::new(&adb);
            lock.args(["-s", serial, "shell", "settings", "put", "system", "accelerometer_rotation", "0"]);
            let _ = process::run(lock, ADB_QUICK, None);
            let mut cmd = Command::new(&adb);
            cmd.args(["-s", serial, "shell", "settings", "put", "system", "user_rotation", &rot]);
            let out = process::run(cmd, ADB_QUICK, None)?;
            if !out.success {
                return Err(IdeError::unavailable(format!("Failed to rotate screen: {}", out.stderr.trim())));
            }
            crate::notify_mirror_reset(serial);
            return Ok(());
        }
    }
    crate::notify_mirror_activity(serial);
    Ok(())
}

fn validate_font_scale(raw: &str) -> IdeResult<&str> {
    let trimmed = raw.trim();
    let parsed: f32 = trimmed.parse().map_err(|_| IdeError::invalid("Font scale must be a decimal number"))?;
    if !(0.5..=2.0).contains(&parsed) {
        return Err(IdeError::invalid("Font scale must be between 0.5 and 2.0"));
    }
    Ok(trimmed)
}

/// Switches a USB-connected device to listen for ADB over TCP/IP (`adb -s <serial> tcpip <port>`).
pub fn adb_tcpip(serial: &str, port: u16, sdk_root: Option<&Path>) -> IdeResult<String> {
    if port < 1024 {
        return Err(IdeError::invalid("TCP/IP port must be >= 1024"));
    }
    let adb = resolve_adb(sdk_root)?;
    let port_str = port.to_string();
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "tcpip", &port_str]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_owned();
    if !out.success {
        return Err(IdeError::unavailable(if combined.is_empty() { "adb tcpip failed".to_owned() } else { combined }));
    }
    Ok(combined)
}

/// Parses `adb mdns services` stdout lines into structured mDNS entries.
pub fn parse_mdns_services(output: &str) -> Vec<AndroidMdnsService> {
    let mut services = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of") {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() >= 3 {
            services.push(AndroidMdnsService {
                name: cols[0].to_owned(),
                service_type: cols[1].to_owned(),
                address: cols[2].to_owned(),
            });
        }
    }
    services
}

/// Lists discovered ADB wireless mDNS services (`adb mdns services`).
pub fn adb_mdns_services(sdk_root: Option<&Path>) -> IdeResult<Vec<AndroidMdnsService>> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["mdns", "services"]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    if !out.success {
        return Ok(Vec::new());
    }
    Ok(parse_mdns_services(&out.stdout))
}

/// Starts recording `serial`'s screen to a temporary device `.mp4` via `adb shell screenrecord`.
pub fn adb_screenrecord_start(serial: &str, sdk_root: Option<&Path>) -> IdeResult<String> {
    let mut map = SCREEN_RECORDS.lock().map_err(|_| IdeError::internal("screenrecord lock poisoned"))?;
    if map.contains_key(serial) {
        return Err(IdeError::invalid("Screen recording is already running for this device"));
    }
    let adb = resolve_adb(sdk_root)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let remote = format!("/sdcard/openidea_rec_{ts}.mp4");
    let mut cmd = Command::new(&adb);
    cmd.args(["-s", serial, "shell", "screenrecord", "--time-limit", "180", &remote]);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let child = prepare(&mut cmd).spawn()?;
    map.insert(serial.to_owned(), ActiveScreenRecord { child, remote_path: remote.clone(), adb });
    Ok(remote)
}

/// Stops an active screen recording on `serial`, pulls the `.mp4` locally, and cleans up the device file.
pub fn adb_screenrecord_stop(serial: &str, sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    let active = {
        let mut map = SCREEN_RECORDS.lock().map_err(|_| IdeError::internal("screenrecord lock poisoned"))?;
        map.remove(serial).ok_or_else(|| IdeError::invalid("No active screen recording for this device"))?
    };
    let adb = sdk_root.and_then(adb_in_sdk).unwrap_or(active.adb);
    // Ask Android's screenrecord to flush MP4 trailer cleanly via SIGINT.
    let mut sig = Command::new(&adb);
    sig.args(["-s", serial, "shell", "pkill", "-INT", "screenrecord"]);
    let _ = process::run(sig, Duration::from_secs(5), None);

    let mut child = active.child;
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    let _ = child.kill();
    let _ = child.wait();
    // Brief pause so the MP4 moov atom is flushed to /sdcard before pull.
    std::thread::sleep(Duration::from_millis(400));

    let safe_serial: String = serial.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let dest = std::env::temp_dir().join(format!("openidea-android-{safe_serial}-{ts}.mp4"));

    let mut pull = Command::new(&adb);
    pull.args(["-s", serial, "pull", &active.remote_path]).arg(&dest);
    let pull_out = process::run(pull, Duration::from_secs(60), None)?;

    let mut rm = Command::new(&adb);
    rm.args(["-s", serial, "shell", "rm", "-f", &active.remote_path]);
    let _ = process::run(rm, Duration::from_secs(5), None);

    if !pull_out.success || !dest.is_file() {
        let msg = if !pull_out.stderr.trim().is_empty() { pull_out.stderr.trim() } else { pull_out.stdout.trim() };
        return Err(IdeError::unavailable(if msg.is_empty() {
            "Failed to pull screen recording from device".to_owned()
        } else {
            msg.to_owned()
        }));
    }
    Ok(dest)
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

/// Lists connected Android devices using an optional explicit Android SDK root for `adb`.
pub fn adb_devices(sdk_root: Option<&Path>) -> IdeResult<Vec<AndroidDevice>> {
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["devices", "-l"]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    if !out.success {
        let message = out.stderr.trim();
        return Err(IdeError::unavailable(if message.is_empty() {
            "adb devices failed".to_owned()
        } else {
            format!("adb devices failed: {message}")
        }));
    }
    Ok(parse_devices(&out.stdout))
}

/// Filter options for a bounded `adb logcat -d` snapshot.
#[derive(Clone, Debug, Default)]
pub struct LogcatSnapshotQuery<'a> {
    pub limit: usize,
    pub min_level: Option<LogcatLevel>,
    pub tag: Option<&'a str>,
    pub query: Option<&'a str>,
}

/// Parses a single-letter or named Android logcat priority (`V`, `D`, `I`, `W`, `E`, `F`).
pub fn parse_logcat_min_level(raw: &str) -> IdeResult<LogcatLevel> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "v" | "verbose" => Ok(LogcatLevel::Verbose),
        "d" | "debug" => Ok(LogcatLevel::Debug),
        "i" | "info" => Ok(LogcatLevel::Info),
        "w" | "warn" | "warning" => Ok(LogcatLevel::Warn),
        "e" | "error" => Ok(LogcatLevel::Error),
        "f" | "fatal" | "a" | "assert" => Ok(LogcatLevel::Fatal),
        other => Err(IdeError::invalid(format!("Invalid logcat level `{other}`; expected one of V, D, I, W, E, F"))),
    }
}

/// Filters parsed logcat lines according to `query` and returns at most the last `limit` matches.
pub fn filter_logcat_lines(lines: Vec<LogcatLine>, query: &LogcatSnapshotQuery<'_>) -> Vec<LogcatLine> {
    let limit = query.limit.clamp(1, 500);
    let tag_filter = query.tag.map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty());
    let text_filter = query.query.map(|q| q.trim().to_ascii_lowercase()).filter(|q| !q.is_empty());

    let mut matched: Vec<LogcatLine> = lines
        .into_iter()
        .filter(|line| {
            if let Some(min) = query.min_level {
                if line.level == LogcatLevel::Unknown || line.level < min {
                    return false;
                }
            }
            if let Some(ref tag) = tag_filter
                && !line.tag.to_ascii_lowercase().contains(tag)
            {
                return false;
            }
            if let Some(ref text) = text_filter {
                let in_tag = line.tag.to_ascii_lowercase().contains(text);
                let in_msg = line.message.to_ascii_lowercase().contains(text);
                let in_pid = line.pid.to_string() == *text;
                if !in_tag && !in_msg && !in_pid {
                    return false;
                }
            }
            true
        })
        .collect();
    if matched.len() > limit {
        matched.drain(0..matched.len() - limit);
    }
    matched
}

/// Captures a bounded non-streaming logcat snapshot (`adb -s <serial> logcat -d -v threadtime`).
pub fn adb_logcat_snapshot(
    serial: &str,
    query: &LogcatSnapshotQuery<'_>,
    sdk_root: Option<&Path>,
) -> IdeResult<Vec<LogcatLine>> {
    let adb = resolve_adb(sdk_root)?;
    let limit = query.limit.clamp(1, 500);
    let has_filter = query.min_level.is_some()
        || query.tag.is_some_and(|t| !t.trim().is_empty())
        || query.query.is_some_and(|q| !q.trim().is_empty());
    let fetch = if has_filter { (limit * 6).clamp(300, 3000) } else { limit };
    let fetch_str = fetch.to_string();

    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "logcat", "-d", "-v", "threadtime", "-t", &fetch_str]);
    let out = process::run(cmd, ADB_QUICK, None)?;
    if !out.success {
        let msg = out.stderr.trim();
        return Err(IdeError::unavailable(if msg.is_empty() {
            format!("adb logcat snapshot failed for {serial}")
        } else {
            format!("adb logcat snapshot failed: {msg}")
        }));
    }
    let parsed: Vec<LogcatLine> = out.stdout.lines().filter(|l| !l.trim().is_empty()).map(parse_line).collect();
    Ok(filter_logcat_lines(parsed, query))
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
        assert!(validate_font_scale("1.15").is_ok());
        assert!(validate_font_scale("3.5").is_err());
        assert!(validate_font_scale("abc").is_err());
    }

    #[test]
    fn parses_adb_mdns_services_output() {
        let sample = "\
List of discovered mdns services
adb-123456-abcdef\t_adb-tls-pairing._tcp\t192.168.1.42:37123
adb-123456-abcdef\t_adb-tls-connect._tcp\t192.168.1.42:41234
";
        let services = parse_mdns_services(sample);
        assert_eq!(services.len(), 2);
        assert_eq!(services[0].service_type, "_adb-tls-pairing._tcp");
        assert_eq!(services[0].address, "192.168.1.42:37123");
        assert_eq!(services[1].service_type, "_adb-tls-connect._tcp");
    }

    #[test]
    fn filters_logcat_snapshot_by_level_tag_and_query() {
        let raw = [
            "--------- beginning of main",
            "04-12 10:00:00.001  1000  1001 D MyApp   : starting up",
            "04-12 10:00:00.002  1000  1001 I MyApp   : loaded user",
            "04-12 10:00:00.003  1000  1002 W Other   : slow network",
            "04-12 10:00:00.004  1000  1001 E MyApp   : crash on login",
        ];
        let parsed: Vec<LogcatLine> = raw.into_iter().map(parse_line).collect();
        let filtered = filter_logcat_lines(
            parsed,
            &LogcatSnapshotQuery {
                limit: 10,
                min_level: Some(LogcatLevel::Warn),
                tag: Some("myapp"),
                query: Some("login"),
            },
        );
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].level, LogcatLevel::Error);
        assert_eq!(filtered[0].tag, "MyApp");
        assert!(filtered[0].message.contains("crash on login"));
        assert_eq!(parse_logcat_min_level("warn").unwrap(), LogcatLevel::Warn);
        assert!(parse_logcat_min_level("nope").is_err());
    }
}
