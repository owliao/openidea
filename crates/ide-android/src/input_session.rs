//! Sub-millisecond Android touch, scroll, key, and text injection via a tiny persistent
//! `app_process` helper (`InputAgent`) kept alive over the local ADB smart-socket.
//!
//! Eliminates the 300–600 ms per-event ART VM startup overhead of `adb shell input ...` and
//! enables true 60 Hz real-time dragging (`ACTION_DOWN` -> `ACTION_MOVE`* -> `ACTION_UP`) and
//! native mouse-wheel scrolling (`ACTION_SCROLL`). Automatically falls back if a locked-down OEM
//! device denies `INJECT_EVENTS` (`SecurityException`).

use crate::mirror::{adb_exec_fast_text, adb_open_service, notify_mirror_activity};
use crate::{adb_executable, adb_in_sdk, process};
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const INPUT_AGENT_DEX: &[u8] = include_bytes!("../../../java/android-input/openidea-android-input.dex");
const REMOTE_DEX_PATH: &str = "/data/local/tmp/openidea-input-v2.dex";
const AGENT_MAIN_CLASS: &str = "ai.openidea.android.InputAgent";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(4);
const DEPLOY_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_COOLDOWN: Duration = Duration::from_secs(5);

/// Low-latency interactive input event delivered from the Live Preview viewport to Android.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AndroidLiveInput {
    TouchDown { x: i32, y: i32 },
    TouchMove { x: i32, y: i32 },
    TouchUp { x: i32, y: i32 },
    TouchCancel { x: i32, y: i32 },
    PinchDown { x1: i32, y1: i32, x2: i32, y2: i32 },
    PinchMove { x1: i32, y1: i32, x2: i32, y2: i32 },
    PinchUp { x1: i32, y1: i32, x2: i32, y2: i32 },
    PinchCancel { x1: i32, y1: i32, x2: i32, y2: i32 },
    Scroll { x: i32, y: i32, vscroll: f32, hscroll: f32 },
    KeyEvent { keycode: u32, meta_state: Option<u32> },
    Text { text: String },
}

fn format_input_line(input: &AndroidLiveInput) -> Option<String> {
    match input {
        AndroidLiveInput::TouchDown { x, y } => Some(format!("d {x} {y}\n")),
        AndroidLiveInput::TouchMove { x, y } => Some(format!("m {x} {y}\n")),
        AndroidLiveInput::TouchUp { x, y } => Some(format!("u {x} {y}\n")),
        AndroidLiveInput::TouchCancel { x, y } => Some(format!("c {x} {y}\n")),
        AndroidLiveInput::PinchDown { x1, y1, x2, y2 } => Some(format!("p d {x1} {y1} {x2} {y2}\n")),
        AndroidLiveInput::PinchMove { x1, y1, x2, y2 } => Some(format!("p m {x1} {y1} {x2} {y2}\n")),
        AndroidLiveInput::PinchUp { x1, y1, x2, y2 } => Some(format!("p u {x1} {y1} {x2} {y2}\n")),
        AndroidLiveInput::PinchCancel { x1, y1, x2, y2 } => Some(format!("p c {x1} {y1} {x2} {y2}\n")),
        AndroidLiveInput::Scroll { x, y, vscroll, hscroll } => {
            let v = if vscroll.is_finite() { vscroll.clamp(-32.0, 32.0) } else { 0.0 };
            let h = if hscroll.is_finite() { hscroll.clamp(-32.0, 32.0) } else { 0.0 };
            if v == 0.0 && h == 0.0 {
                return None;
            }
            Some(format!("w {x} {y} {v:.3} {h:.3}\n"))
        }
        AndroidLiveInput::KeyEvent { keycode, meta_state } => match meta_state.unwrap_or(0) {
            0 => Some(format!("k {keycode}\n")),
            meta => Some(format!("k {keycode} {meta}\n")),
        },
        AndroidLiveInput::Text { text } => {
            let clean: String = text.chars().filter(|c| !c.is_control()).collect();
            if clean.is_empty() { None } else { Some(format!("t {clean}\n")) }
        }
    }
}

struct LiveWriter {
    epoch: u64,
    stream: TcpStream,
}

struct DeviceInputSession {
    serial: String,
    writer: Mutex<Option<LiveWriter>>,
    connect_lock: Mutex<()>,
    next_gen: AtomicU64,
    security_denied: AtomicBool,
    last_failed_at: Mutex<Option<Instant>>,
}

static INPUT_SESSIONS: LazyLock<Mutex<HashMap<String, Arc<DeviceInputSession>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn session_for(serial: &str) -> Arc<DeviceInputSession> {
    let mut map = INPUT_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(serial.to_owned())
        .or_insert_with(|| {
            Arc::new(DeviceInputSession {
                serial: serial.to_owned(),
                writer: Mutex::new(None),
                connect_lock: Mutex::new(()),
                next_gen: AtomicU64::new(1),
                security_denied: AtomicBool::new(false),
                last_failed_at: Mutex::new(None),
            })
        })
        .clone()
}

fn resolve_adb(sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| IdeError::unavailable("adb was not found: install Android SDK platform-tools"))
}

fn stage_local_dex() -> IdeResult<PathBuf> {
    let path = std::env::temp_dir().join(format!("openidea-android-input-{}.dex", INPUT_AGENT_DEX.len()));
    let needs_write = std::fs::metadata(&path).map(|m| m.len() as usize != INPUT_AGENT_DEX.len()).unwrap_or(true);
    if needs_write {
        let tmp = path.with_extension("dex.tmp");
        std::fs::write(&tmp, INPUT_AGENT_DEX)?;
        let _ = std::fs::rename(&tmp, &path);
    }
    Ok(path)
}

fn ensure_dex_deployed(serial: &str, sdk_root: Option<&Path>) -> IdeResult<()> {
    // Fast path: check if the exact-size DEX is already on the device (~5 ms).
    if let Ok(Some(out)) =
        adb_exec_fast_text(serial, &format!("stat -c %s {REMOTE_DEX_PATH} 2>/dev/null"), Duration::from_secs(2))
        && out.trim().parse::<usize>().ok() == Some(INPUT_AGENT_DEX.len())
    {
        return Ok(());
    }

    let local_dex = stage_local_dex()?;
    let adb = resolve_adb(sdk_root)?;

    // Remove any existing read-only 0444 file before pushing so Android 14+ W^X updates succeed.
    let mut rm = Command::new(&adb);
    rm.args(["-s", serial, "shell", "rm", "-f", REMOTE_DEX_PATH]);
    let _ = process::run(rm, Duration::from_secs(5), None);

    let mut push = Command::new(&adb);
    push.args(["-s", serial, "push"]).arg(&local_dex).arg(REMOTE_DEX_PATH);
    let push_out = process::run(push, DEPLOY_TIMEOUT, None)?;
    if !push_out.success {
        return Err(IdeError::unavailable(format!("Failed to push input helper: {}", push_out.stderr.trim())));
    }

    // Android 14+ ART requires DEX files loaded by app_process to be read-only (0444).
    let mut chmod = Command::new(&adb);
    chmod.args(["-s", serial, "shell", "chmod", "444", REMOTE_DEX_PATH]);
    let _ = process::run(chmod, Duration::from_secs(5), None);
    Ok(())
}

impl DeviceInputSession {
    fn try_write_fast(&self, line: &str) -> bool {
        let Ok(mut guard) = self.writer.lock() else {
            return false;
        };
        if let Some(ref mut active) = *guard {
            if active.stream.write_all(line.as_bytes()).is_ok() && active.stream.flush().is_ok() {
                return true;
            }
            // Broken pipe / closed socket — drop so next attempt reconnects cleanly.
            *guard = None;
        }
        false
    }

    fn is_in_cooldown(&self) -> bool {
        self.last_failed_at.lock().ok().and_then(|g| *g).is_some_and(|t| t.elapsed() < RETRY_COOLDOWN)
    }

    fn ensure_connected(self: &Arc<Self>, sdk_root: Option<&Path>) -> bool {
        if self.security_denied.load(Ordering::Acquire) || self.is_in_cooldown() {
            return false;
        }
        let Ok(_guard) = self.connect_lock.lock() else {
            return false;
        };
        if self.security_denied.load(Ordering::Acquire) || self.is_in_cooldown() {
            return false;
        }
        if self.writer.lock().ok().is_some_and(|w| w.is_some()) {
            return true;
        }

        if ensure_dex_deployed(&self.serial, sdk_root).is_err() {
            if let Ok(mut ts) = self.last_failed_at.lock() {
                *ts = Some(Instant::now());
            }
            return false;
        }

        let service = format!("exec:CLASSPATH={REMOTE_DEX_PATH} app_process / {AGENT_MAIN_CLASS}");
        let stream = match adb_open_service(&self.serial, &service, STARTUP_TIMEOUT) {
            Ok(s) => s,
            Err(_) => {
                if let Ok(mut ts) = self.last_failed_at.lock() {
                    *ts = Some(Instant::now());
                }
                return false;
            }
        };

        let Ok(reader_stream) = stream.try_clone() else {
            return false;
        };

        // Wait for `READY` handshake line from InputAgent.
        let mut reader = BufReader::new(reader_stream);
        let mut ready = false;
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let mut line = String::new();
        while Instant::now() < deadline {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed == "READY" {
                        ready = true;
                        break;
                    }
                    if trimmed.starts_with("ERR:SECURITY") {
                        self.security_denied.store(true, Ordering::Release);
                        return false;
                    }
                    if trimmed.starts_with("ERR:") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        if !ready {
            if let Ok(mut ts) = self.last_failed_at.lock() {
                *ts = Some(Instant::now());
            }
            return false;
        }

        let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
        let _ = reader.get_ref().set_read_timeout(None);

        let epoch = self.next_gen.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut w) = self.writer.lock() {
            *w = Some(LiveWriter { epoch, stream });
        }
        if let Ok(mut ts) = self.last_failed_at.lock() {
            *ts = None;
        }

        // Background monitor detects unexpected EOF or runtime `ERR:SECURITY` and clears the handle.
        let session = Arc::clone(self);
        let _ = std::thread::Builder::new().name(format!("android-input-{}", self.serial)).spawn(move || {
            let mut msg = String::new();
            loop {
                msg.clear();
                match reader.read_line(&mut msg) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if msg.trim().starts_with("ERR:SECURITY") {
                            session.security_denied.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
            }
            if let Ok(mut w) = session.writer.lock()
                && w.as_ref().is_some_and(|active| active.epoch == epoch)
            {
                *w = None;
            }
        });

        true
    }
}

/// Pre-warms the persistent `InputAgent` daemon for `serial` on a background thread so the very
/// first touch or drag after opening Live Preview has sub-millisecond latency.
pub fn warm_input_session(serial: &str, sdk_root: Option<&Path>) {
    let session = session_for(serial);
    if session.security_denied.load(Ordering::Acquire) || session.writer.lock().ok().is_some_and(|w| w.is_some()) {
        return;
    }
    let sdk = sdk_root.map(Path::to_path_buf);
    let _ = std::thread::Builder::new().name(format!("android-input-warm-{serial}")).spawn(move || {
        let _ = session.ensure_connected(sdk.as_deref());
    });
}

/// Attempts to inject a key event through an already-connected live `InputAgent` session
/// without blocking to start one; returns `true` if delivered immediately.
pub(crate) fn try_send_keyevent_fast(serial: &str, keycode: u32) -> bool {
    let session = session_for(serial);
    if session.security_denied.load(Ordering::Acquire) {
        return false;
    }
    let line = format!("k {keycode}\n");
    if session.try_write_fast(&line) {
        notify_mirror_activity(serial);
        return true;
    }
    false
}

/// Sends a real-time touch, scroll, key, or text event to `serial` via the persistent
/// `InputAgent` session.
///
/// Returns `Ok(true)` when injected directly via `InputAgent` (< 1 ms), or `Ok(false)` when
/// `InputAgent` is unavailable on this device (signaling the caller to use standard `adb shell
/// input` fallback).
pub fn send_live_input(serial: &str, input: AndroidLiveInput, sdk_root: Option<&Path>) -> IdeResult<bool> {
    let Some(line) = format_input_line(&input) else {
        return Ok(true);
    };

    let session = session_for(serial);
    if session.security_denied.load(Ordering::Acquire) {
        return Ok(false);
    }

    if session.try_write_fast(&line) {
        notify_mirror_activity(serial);
        return Ok(true);
    }

    // Avoid blocking a high-frequency move/cancel event on connection setup if not yet ready.
    if matches!(
        input,
        AndroidLiveInput::TouchMove { .. }
            | AndroidLiveInput::TouchCancel { .. }
            | AndroidLiveInput::PinchMove { .. }
            | AndroidLiveInput::PinchCancel { .. }
    ) {
        return Ok(false);
    }

    if session.ensure_connected(sdk_root) && session.try_write_fast(&line) {
        notify_mirror_activity(serial);
        return Ok(true);
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_live_input_protocol_lines_and_sanitizes_values() {
        assert_eq!(format_input_line(&AndroidLiveInput::TouchDown { x: 120, y: 340 }).as_deref(), Some("d 120 340\n"));
        assert_eq!(format_input_line(&AndroidLiveInput::TouchMove { x: 125, y: 360 }).as_deref(), Some("m 125 360\n"));
        assert_eq!(format_input_line(&AndroidLiveInput::TouchUp { x: 125, y: 360 }).as_deref(), Some("u 125 360\n"));
        assert_eq!(format_input_line(&AndroidLiveInput::TouchCancel { x: 0, y: 0 }).as_deref(), Some("c 0 0\n"));
        assert_eq!(
            format_input_line(&AndroidLiveInput::PinchDown { x1: 200, y1: 400, x2: 800, y2: 1200 }).as_deref(),
            Some("p d 200 400 800 1200\n"),
        );
        assert_eq!(
            format_input_line(&AndroidLiveInput::PinchMove { x1: 150, y1: 350, x2: 850, y2: 1250 }).as_deref(),
            Some("p m 150 350 850 1250\n"),
        );
        assert_eq!(
            format_input_line(&AndroidLiveInput::PinchUp { x1: 150, y1: 350, x2: 850, y2: 1250 }).as_deref(),
            Some("p u 150 350 850 1250\n"),
        );
        assert_eq!(
            format_input_line(&AndroidLiveInput::Scroll { x: 500, y: 800, vscroll: -2.5, hscroll: 0.0 }).as_deref(),
            Some("w 500 800 -2.500 0.000\n"),
        );
        assert_eq!(
            format_input_line(&AndroidLiveInput::Scroll { x: 500, y: 800, vscroll: f32::NAN, hscroll: 0.0 }),
            None,
        );
        assert_eq!(
            format_input_line(&AndroidLiveInput::KeyEvent { keycode: 4, meta_state: None }).as_deref(),
            Some("k 4\n"),
        );
        assert_eq!(
            format_input_line(&AndroidLiveInput::KeyEvent { keycode: 29, meta_state: Some(0x1000) }).as_deref(),
            Some("k 29 4096\n"),
        );
        assert_eq!(
            format_input_line(&AndroidLiveInput::Text { text: "hi\n你好".to_owned() }).as_deref(),
            Some("t hi你好\n"),
        );
        assert_eq!(format_input_line(&AndroidLiveInput::Text { text: "\r\n".to_owned() }), None);
    }

    #[test]
    fn embedded_input_agent_dex_has_valid_dex_magic() {
        assert!(INPUT_AGENT_DEX.len() > 100);
        assert!(INPUT_AGENT_DEX.starts_with(b"dex\n03"));
    }
}
