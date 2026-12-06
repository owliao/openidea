//! Live Android device screen mirroring over ADB with zero external dependencies (no scrcpy or
//! ffmpeg required).
//!
//! Two-tier streaming pipeline:
//! 1. **Primary (H.264 hardware stream)**: streams raw Annex-B H.264 from Android's built-in
//!    `screenrecord --output-format=h264 -` over the local ADB smart-socket (`127.0.0.1:5037`),
//!    parses NAL units in Rust, extracts SPS/PPS into an ISO-BMFF `avcC` decoder config, and emits
//!    length-prefixed AVCC access units for hardware-accelerated WebCodecs `VideoDecoder` playback
//!    (~30–60 FPS, ~30–80ms latency, near-zero idle bandwidth). Automatically handles the 180s
//!    `screenrecord` time limit and screen rotation restarts.
//! 2. **Fallback (pipelined framebuffer)**: if WebCodecs is unavailable or the device/emulator
//!    cannot stream H.264 (e.g. broken emulator OMX encoder or concurrent recording), seamlessly
//!    falls back to a pipelined direct-socket `screencap` loop with zero subprocess spawning,
//!    ping-pong buffer reuse, SIMD CRC-32 (`flate2::Crc`), and idle backoff with instant input
//!    wakeup.

use crate::{adb_executable, adb_in_sdk, png_dimensions};
use base64::Engine as _;
use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};
use ide_core::process::prepare;
use ide_core::{CancellationToken, IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const DEFAULT_MAX_DIM: u32 = 960;
const FALLBACK_PNG_MAX_DIM: u32 = 640;
const MIN_MAX_DIM: u32 = 240;
const MAX_MAX_DIM: u32 = 1600;

/// How long to wait for the very first H.264 IDR keyframe before falling back to framebuffer mode.
const H264_STARTUP_TIMEOUT: Duration = Duration::from_millis(2400);
/// If H.264 hasn't emitted its first keyframe after this grace period (e.g. completely static
/// screen), emit one quick initial PNG snapshot so the viewport isn't blank while waiting.
const H264_INITIAL_SNAPSHOT_GRACE: Duration = Duration::from_millis(450);
/// Read timeout on the H.264 stream used both for low-latency cancellation checks and to flush
/// the final NAL unit of a UI animation burst once the screen goes idle.
const H264_READ_TIMEOUT: Duration = Duration::from_millis(16);
/// If H.264 already sent SPS/PPS on a static screen, wait at most this long after user input
/// before treating a silent encoder (e.g. broken emulator OMX) as stalled and falling back.
const H264_POST_ACTIVITY_TIMEOUT: Duration = Duration::from_millis(1600);
/// Minimum interval between lightweight display-orientation checks triggered by user activity.
const ORIENTATION_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// Wait briefly after user activity so app-initiated rotation finishes before querying `cur=WxH`.
const ORIENTATION_CHECK_SETTLE: Duration = Duration::from_millis(450);
const SCREENRECORD_PID_PREFIX: &[u8] = b"OPENIDEA_SR_PID=";
/// Overall timeout for a single `screencap` capture over ADB socket.
const SCREENCAP_TIMEOUT: Duration = Duration::from_secs(10);

/// Encoding format of a live screen mirror frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AndroidFrameCodec {
    /// Lossless PNG still image (initial snapshot or fallback stream).
    Png,
    /// Length-prefixed AVCC H.264 access unit for WebCodecs `VideoDecoder`.
    H264Avcc,
}

/// One captured screen frame or encoded H.264 access unit delivered to the live preview viewport.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidScreenFrame {
    /// Payload codec (`png` or `h264Avcc`).
    pub codec: AndroidFrameCodec,
    /// Standard base64-encoded payload bytes (PNG bytes or 4-byte length-prefixed AVCC NALs).
    pub data_base64: String,
    /// True for H.264 IDR keyframes and all PNG frames.
    pub is_keyframe: bool,
    /// WebCodecs AVC codec string (e.g. `avc1.42C01F`), present on H.264 keyframes.
    pub h264_codec: Option<String>,
    /// Base64-encoded ISO-BMFF `avcC` decoder config record, present on H.264 keyframes.
    pub h264_config_base64: Option<String>,
    /// Monotonic microsecond timestamp since stream start (for `EncodedVideoChunk`).
    pub timestamp_us: u64,
    /// Native device width in pixels (used to map pointer events back to exact device coords).
    pub device_width: u32,
    /// Native device height in pixels.
    pub device_height: u32,
    /// Encoded preview image/video width in pixels.
    pub preview_width: u32,
    /// Encoded preview image/video height in pixels.
    pub preview_height: u32,
    /// Monotonically increasing frame counter.
    pub seq: u64,
}

#[derive(Default)]
struct WakeCounters {
    activity: HashMap<String, u64>,
    reset: HashMap<String, u64>,
}

static MIRROR_WAKE: LazyLock<(Mutex<WakeCounters>, Condvar)> =
    LazyLock::new(|| (Mutex::new(WakeCounters::default()), Condvar::new()));

/// Signals any active live mirror stream for `serial` that user input just occurred so it wakes
/// immediately from idle backoff and captures the updated screen without delay.
pub fn notify_mirror_activity(serial: &str) {
    let (lock, cvar) = &*MIRROR_WAKE;
    if let Ok(mut state) = lock.lock() {
        let entry = state.activity.entry(serial.to_owned()).or_insert(0);
        *entry = entry.wrapping_add(1);
        cvar.notify_all();
    }
}

/// Signals an active live mirror stream for `serial` to reconfigure (for example after screen
/// rotation) so H.264 `screenrecord` restarts cleanly with updated dimensions.
pub fn notify_mirror_reset(serial: &str) {
    let (lock, cvar) = &*MIRROR_WAKE;
    if let Ok(mut state) = lock.lock() {
        let act = state.activity.entry(serial.to_owned()).or_insert(0);
        *act = act.wrapping_add(1);
        let rst = state.reset.entry(serial.to_owned()).or_insert(0);
        *rst = rst.wrapping_add(1);
        cvar.notify_all();
    }
}

fn current_activity_gen(serial: &str) -> u64 {
    let (lock, _) = &*MIRROR_WAKE;
    lock.lock().ok().and_then(|s| s.activity.get(serial).copied()).unwrap_or(0)
}

fn current_reset_gen(serial: &str) -> u64 {
    let (lock, _) = &*MIRROR_WAKE;
    lock.lock().ok().and_then(|s| s.reset.get(serial).copied()).unwrap_or(0)
}

fn wait_with_wake(serial: &str, seen_gen: u64, duration: Duration, cancel: &CancellationToken) -> u64 {
    let (lock, cvar) = &*MIRROR_WAKE;
    let deadline = Instant::now() + duration;
    let Ok(mut guard) = lock.lock() else {
        return seen_gen;
    };
    loop {
        if cancel.is_cancelled() {
            return seen_gen;
        }
        let now_gen = guard.activity.get(serial).copied().unwrap_or(0);
        if now_gen != seen_gen {
            return now_gen;
        }
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return now_gen;
        };
        let step = rem.min(Duration::from_millis(30));
        let Ok((next_guard, _)) = cvar.wait_timeout(guard, step) else {
            return now_gen;
        };
        guard = next_guard;
    }
}

fn resolve_adb(sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| IdeError::unavailable("adb was not found: install Android SDK platform-tools"))
}

// ---------------------------------------------------------------------------
// Direct ADB Smart-Socket client (127.0.0.1:5037) — zero subprocess spawning
// ---------------------------------------------------------------------------

fn direct_adb_socket_addr() -> Option<SocketAddr> {
    // Respect custom socket overrides by deferring to the `adb` CLI.
    if std::env::var_os("ADB_SERVER_SOCKET").is_some() {
        return None;
    }
    let port = std::env::var("ANDROID_ADB_SERVER_PORT").ok().and_then(|s| s.trim().parse::<u16>().ok()).unwrap_or(5037);
    Some(SocketAddr::from(([127, 0, 0, 1], port)))
}

fn adb_send_cmd(stream: &mut TcpStream, cmd: &str) -> std::io::Result<()> {
    let header = format!("{:04x}", cmd.len());
    stream.write_all(header.as_bytes())?;
    stream.write_all(cmd.as_bytes())?;
    stream.flush()?;

    let mut status = [0u8; 4];
    stream.read_exact(&mut status)?;
    if &status == b"OKAY" {
        return Ok(());
    }
    if &status == b"FAIL" {
        let mut len_hex = [0u8; 4];
        stream.read_exact(&mut len_hex)?;
        let len_str = std::str::from_utf8(&len_hex).unwrap_or("0");
        let err_len = usize::from_str_radix(len_str, 16).unwrap_or(0).min(4096);
        let mut msg = vec![0u8; err_len];
        let _ = stream.read_exact(&mut msg);
        return Err(std::io::Error::other(String::from_utf8_lossy(&msg).trim().to_owned()));
    }
    Err(std::io::Error::other(format!("Unexpected ADB protocol status: {:?}", status)))
}

pub(crate) fn adb_open_service(serial: &str, service: &str, read_timeout: Duration) -> std::io::Result<TcpStream> {
    let addr = direct_adb_socket_addr().ok_or_else(|| std::io::Error::other("Direct ADB socket disabled"))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    adb_send_cmd(&mut stream, &format!("host:transport:{serial}"))?;
    adb_send_cmd(&mut stream, service)?;
    stream.set_read_timeout(Some(read_timeout))?;
    Ok(stream)
}

/// Runs a short device command directly via the local ADB server TCP socket (`exec:<cmd>`),
/// avoiding the latency of spawning an `adb` child process on every touch/key/query.
/// Returns `Ok(Some(stdout))` when direct TCP succeeded, or `Ok(None)` when the caller should fall
/// back to the `adb` CLI (e.g. daemon not running or custom `ADB_SERVER_SOCKET`).
pub(crate) fn adb_exec_fast_text(serial: &str, command: &str, timeout: Duration) -> IdeResult<Option<String>> {
    let mut stream = match adb_open_service(serial, &format!("exec:{command}"), timeout) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    let mut out = Vec::with_capacity(256);
    match stream.read_to_end(&mut out) {
        Ok(_) => Ok(Some(String::from_utf8_lossy(&out).into_owned())),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            Err(IdeError::unavailable(format!("ADB command timed out: {command}")))
        }
        Err(_) => Ok(None),
    }
}

fn read_stream_cancellable(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    cancel: &CancellationToken,
    deadline: Instant,
) -> std::io::Result<()> {
    buf.clear();
    let mut tmp = [0u8; 65536];
    loop {
        if cancel.is_cancelled() {
            return Err(std::io::Error::new(ErrorKind::Interrupted, "cancelled"));
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(ErrorKind::TimedOut, "screencap timed out"));
        }
        match stream.read(&mut tmp) {
            Ok(0) => return Ok(()),
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
}

// ---------------------------------------------------------------------------
// Display dimensions & H.264 alignment
// ---------------------------------------------------------------------------

fn parse_wh_pair(token: &str) -> Option<(u32, u32)> {
    let cleaned = token.trim_matches(|c: char| !c.is_ascii_digit() && c != 'x' && c != 'X');
    let (w_str, h_str) = cleaned.split_once('x').or_else(|| cleaned.split_once('X'))?;
    let w: u32 = w_str.parse().ok()?;
    let h: u32 = h_str.parse().ok()?;
    if w >= 64 && h >= 64 && w <= 8192 && h <= 8192 { Some((w, h)) } else { None }
}

/// Parses current display `(width, height)` from `dumpsys window displays` (`cur=WxH` already
/// reflects the active rotation) or `wm size` (`Override size:` / `Physical size:`).
fn parse_display_dimensions(output: &str) -> Option<(u32, u32)> {
    // 1. `dumpsys window displays` includes `cur=1080x2400` (rotated to current orientation).
    for token in output.split_whitespace() {
        if let Some(rest) = token.strip_prefix("cur=")
            && let Some(dims) = parse_wh_pair(rest)
        {
            return Some(dims);
        }
    }
    // 2. `wm size`: prefer Override size over Physical size.
    let mut physical = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Override size:")
            && let Some(dims) = parse_wh_pair(rest)
        {
            return Some(dims);
        }
        if let Some(rest) = trimmed.strip_prefix("Physical size:")
            && let Some(dims) = parse_wh_pair(rest)
        {
            physical = Some(dims);
        }
    }
    physical
}

fn query_device_dimensions(adb: &Path, serial: &str) -> Option<(u32, u32)> {
    if let Ok(Some(out)) = adb_exec_fast_text(serial, "dumpsys window displays", Duration::from_secs(3))
        && let Some(dims) = parse_display_dimensions(&out)
    {
        return Some(dims);
    }
    if let Ok(Some(out)) = adb_exec_fast_text(serial, "wm size", Duration::from_secs(3))
        && let Some(dims) = parse_display_dimensions(&out)
    {
        return Some(dims);
    }
    // Fallback to `adb` CLI if direct socket is unavailable.
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "wm", "size"]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let output = prepare(&mut cmd).output().ok()?;
    if output.status.success() {
        return parse_display_dimensions(&String::from_utf8_lossy(&output.stdout));
    }
    None
}

fn target_dimensions(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_dim {
        return (width, height);
    }
    let dst_w = ((width as u64 * max_dim as u64) / longest as u64).max(1) as u32;
    let dst_h = ((height as u64 * max_dim as u64) / longest as u64).max(1) as u32;
    (dst_w, dst_h)
}

/// Computes 16-pixel-aligned target dimensions for Android hardware H.264 MediaCodec encoders.
fn h264_target_dimensions(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let (raw_w, raw_h) = target_dimensions(width, height, max_dim);
    let align16 = |v: u32, limit: u32| -> u32 {
        let capped = v.min(limit);
        let aligned = (capped / 16) * 16;
        if aligned >= 16 { aligned } else { (capped & !1).max(2) }
    };
    (align16(raw_w, width), align16(raw_h, height))
}

fn h264_bitrate_for_dim(max_side: u32) -> u32 {
    match max_side {
        0..=480 => 1_500_000,
        481..=768 => 2_500_000,
        769..=1080 => 3_500_000,
        _ => 5_000_000,
    }
}

// ---------------------------------------------------------------------------
// H.264 Annex-B parser & ISO-BMFF `avcC` builder
// ---------------------------------------------------------------------------

/// Locates the next Annex-B start code (`00 00 00 01` or `00 00 01`) in `data[from..]`,
/// returning `(start_index, start_code_len)`.
fn find_annexb_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    if data.len() < from + 3 {
        return None;
    }
    let mut i = from;
    let limit = data.len() - 2;
    while i < limit {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if i > from && data[i - 1] == 0 {
                return Some((i - 1, 4));
            }
            return Some((i, 3));
        }
        i += 1;
    }
    None
}

/// Builds a WebCodecs AVC codec string (`avc1.PPCCLL`) and ISO/IEC 14496-15 `avcC` decoder
/// configuration record from raw SPS and PPS NAL units (without Annex-B start codes).
fn build_avcc_record(sps: &[u8], pps: &[u8]) -> Option<(String, Vec<u8>)> {
    if sps.len() < 4 || pps.is_empty() || sps.len() > u16::MAX as usize || pps.len() > u16::MAX as usize {
        return None;
    }
    let profile = sps[1];
    let compat = sps[2];
    let level = sps[3];
    let codec = format!("avc1.{profile:02X}{compat:02X}{level:02X}");

    let mut avcc = Vec::with_capacity(11 + sps.len() + pps.len());
    avcc.push(1); // configurationVersion
    avcc.push(profile); // AVCProfileIndication
    avcc.push(compat); // profile_compatibility
    avcc.push(level); // AVCLevelIndication
    avcc.push(0xFF); // reserved(6) + lengthSizeMinusOne(2) = 3 (4-byte length prefix)
    avcc.push(0xE1); // reserved(3) + numOfSequenceParameterSets(5) = 1
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1); // numOfPictureParameterSets = 1
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    Some((codec, avcc))
}

#[derive(Debug, PartialEq, Eq)]
struct H264AccessUnit {
    is_keyframe: bool,
    /// 4-byte big-endian length-prefixed VCL NAL unit(s) ready for WebCodecs AVCC mode.
    avcc_payload: Vec<u8>,
    /// Populated on keyframes.
    codec: Option<String>,
    /// Base64-encoded `avcC` box, populated on keyframes.
    avcc_config_base64: Option<String>,
}

/// Stateful Annex-B H.264 byte-stream demuxer producing AVCC access units for WebCodecs.
struct H264StreamAssembler {
    buf: Vec<u8>,
    synced: bool,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    codec: Option<String>,
    avcc_base64: Option<String>,
    sent_keyframe: bool,
    pending_au_bytes: Vec<u8>,
    pending_au_is_key: Option<bool>,
}

impl H264StreamAssembler {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            synced: false,
            sps: None,
            pps: None,
            codec: None,
            avcc_base64: None,
            sent_keyframe: false,
            pending_au_bytes: Vec::with_capacity(32 * 1024),
            pending_au_is_key: None,
        }
    }

    fn push_bytes(&mut self, chunk: &[u8], out: &mut Vec<H264AccessUnit>) {
        if chunk.is_empty() {
            return;
        }
        self.buf.extend_from_slice(chunk);

        if !self.synced {
            if let Some((pos, sc_len)) = find_annexb_start_code(&self.buf, 0) {
                self.buf.drain(0..pos + sc_len);
                self.synced = true;
            } else {
                // Retain at most 3 trailing bytes in case a 4-byte start code straddles reads.
                if self.buf.len() > 3 {
                    let drop_n = self.buf.len() - 3;
                    self.buf.drain(0..drop_n);
                }
                return;
            }
        }

        while let Some((next_pos, next_sc_len)) = find_annexb_start_code(&self.buf, 0) {
            // Copy slice boundaries out before mutating `self.buf`.
            let nal = self.buf[..next_pos].to_vec();
            self.buf.drain(0..next_pos + next_sc_len);
            self.ingest_nal(&nal, out);
        }

        // Low-latency peek: if the next in-flight NAL already begins a new picture
        // (`first_mb_in_slice == 0`, i.e. MSB of byte 1 is 1), flush the completed prior AU now
        // rather than waiting for the subsequent start code.
        if !self.pending_au_bytes.is_empty() && self.buf.len() >= 2 && (self.buf[0] & 0x80) == 0 {
            let next_type = self.buf[0] & 0x1F;
            let starts_new_picture = match next_type {
                6..=9 => true,
                1 | 5 => (self.buf[1] & 0x80) != 0 || self.pending_au_is_key != Some(next_type == 5),
                _ => false,
            };
            if starts_new_picture {
                self.flush_pending_au(out);
            }
        }
    }

    /// Flushes any buffered trailing NAL unit and pending access unit after stream silence
    /// (so the final frame of a UI animation is delivered immediately when the screen goes idle).
    fn flush_idle(&mut self, out: &mut Vec<H264AccessUnit>) {
        if self.synced && !self.buf.is_empty() {
            let first = self.buf[0];
            let nal_type = first & 0x1F;
            if (first & 0x80) == 0 && matches!(nal_type, 1 | 5 | 7 | 8) {
                let nal = std::mem::take(&mut self.buf);
                self.synced = false;
                self.ingest_nal(&nal, out);
            }
        }
        self.flush_pending_au(out);
    }

    fn ingest_nal(&mut self, nal: &[u8], out: &mut Vec<H264AccessUnit>) {
        if nal.is_empty() || (nal[0] & 0x80) != 0 {
            return;
        }
        let nal_type = nal[0] & 0x1F;
        match nal_type {
            7 => {
                self.flush_pending_au(out);
                if self.sps.as_deref() != Some(nal) {
                    self.sps = Some(nal.to_vec());
                    self.rebuild_avcc();
                }
            }
            8 => {
                self.flush_pending_au(out);
                if self.pps.as_deref() != Some(nal) {
                    self.pps = Some(nal.to_vec());
                    self.rebuild_avcc();
                }
            }
            5 | 1 => {
                let is_key = nal_type == 5;
                // In H.264 slice header, `first_mb_in_slice` is ue(v); `ue(0)` starts with bit 1.
                let is_new_au = nal.len() < 2 || (nal[1] & 0x80) != 0 || self.pending_au_is_key != Some(is_key);
                if is_new_au {
                    self.flush_pending_au(out);
                    self.pending_au_is_key = Some(is_key);
                }
                self.pending_au_bytes.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                self.pending_au_bytes.extend_from_slice(nal);
            }
            6 | 9 => {
                self.flush_pending_au(out);
            }
            _ => {}
        }
    }

    fn rebuild_avcc(&mut self) {
        if let (Some(sps), Some(pps)) = (self.sps.as_deref(), self.pps.as_deref())
            && let Some((codec, avcc)) = build_avcc_record(sps, pps)
        {
            self.codec = Some(codec);
            self.avcc_base64 = Some(base64::engine::general_purpose::STANDARD.encode(&avcc));
        }
    }

    fn has_config(&self) -> bool {
        self.codec.is_some() && self.avcc_base64.is_some()
    }

    fn flush_pending_au(&mut self, out: &mut Vec<H264AccessUnit>) {
        if self.pending_au_bytes.is_empty() {
            return;
        }
        let is_key = self.pending_au_is_key.take().unwrap_or(false);
        let payload = std::mem::take(&mut self.pending_au_bytes);
        if is_key {
            let (Some(codec), Some(avcc_b64)) = (self.codec.clone(), self.avcc_base64.clone()) else {
                return;
            };
            self.sent_keyframe = true;
            out.push(H264AccessUnit {
                is_keyframe: true,
                avcc_payload: payload,
                codec: Some(codec),
                avcc_config_base64: Some(avcc_b64),
            });
        } else if self.sent_keyframe {
            out.push(H264AccessUnit {
                is_keyframe: false,
                avcc_payload: payload,
                codec: None,
                avcc_config_base64: None,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Fast Raw RGBA -> Downsampled Sub-Filtered RGB PNG encoder (fallback tier)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixelOrder {
    Rgba,
    Bgra,
}

#[derive(Debug)]
struct RawScreenBuffer<'a> {
    width: u32,
    height: u32,
    order: PixelOrder,
    pixels: &'a [u8],
}

/// Parses Android `screencap` raw binary output (`[w, h, format, (colorspace)]` + 4bpp pixels).
fn parse_raw_screencap(bytes: &[u8]) -> Option<RawScreenBuffer<'_>> {
    if bytes.len() < 16 {
        return None;
    }
    let width = u32::from_le_bytes(bytes[0..4].try_into().ok()?);
    let height = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let format = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return None;
    }
    let order = match format {
        1 | 2 => PixelOrder::Rgba, // PIXEL_FORMAT_RGBA_8888 / RGBX_8888
        5 => PixelOrder::Bgra,     // PIXEL_FORMAT_BGRA_8888
        _ => return None,
    };
    let pixel_len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    let header_len = if bytes.len() == 16 + pixel_len {
        16
    } else if bytes.len() == 12 + pixel_len {
        12
    } else {
        return None;
    };
    Some(RawScreenBuffer { width, height, order, pixels: &bytes[header_len..] })
}

/// Ultra-fast sampled FNV-1a hash used to skip re-encoding unchanged frames.
fn sampled_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let step = (bytes.len() / 8192).max(1);
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        i += step;
    }
    hash ^= bytes.len() as u64;
    hash
}

#[derive(Default)]
struct PngScratch {
    x_map: Vec<usize>,
    filtered_row: Vec<u8>,
    png_out: Vec<u8>,
}

/// Downsamples a raw Android RGBA/BGRA framebuffer and encodes a fast Sub-filtered RGB PNG.
fn downsample_and_encode_png_with_scratch(
    buf: &RawScreenBuffer<'_>,
    max_dim: u32,
    scratch: &mut PngScratch,
) -> IdeResult<(u32, u32)> {
    let (dst_w, dst_h) = target_dimensions(buf.width, buf.height, max_dim);
    let src_w = buf.width as usize;
    let src_h = buf.height as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;

    scratch.x_map.clear();
    scratch.x_map.reserve(dw);
    for x in 0..dw {
        scratch.x_map.push(((x * src_w) / dw) * 4);
    }

    let row_bytes = 1 + dw * 3;
    scratch.filtered_row.resize(row_bytes, 0);
    let mut zlib = ZlibEncoder::new(Vec::with_capacity(dw * dh / 4), Compression::fast());

    let pixels = buf.pixels;
    for y in 0..dh {
        let src_y = (y * src_h) / dh;
        let row_offset = src_y * src_w * 4;
        scratch.filtered_row[0] = 1; // PNG Filter type 1 (Sub): compresses flat UI regions very well.
        let mut prev_r = 0u8;
        let mut prev_g = 0u8;
        let mut prev_b = 0u8;
        let mut out_idx = 1;
        match buf.order {
            PixelOrder::Rgba => {
                for &sx in &scratch.x_map {
                    let p = row_offset + sx;
                    let r = pixels[p];
                    let g = pixels[p + 1];
                    let b = pixels[p + 2];
                    scratch.filtered_row[out_idx] = r.wrapping_sub(prev_r);
                    scratch.filtered_row[out_idx + 1] = g.wrapping_sub(prev_g);
                    scratch.filtered_row[out_idx + 2] = b.wrapping_sub(prev_b);
                    prev_r = r;
                    prev_g = g;
                    prev_b = b;
                    out_idx += 3;
                }
            }
            PixelOrder::Bgra => {
                for &sx in &scratch.x_map {
                    let p = row_offset + sx;
                    let r = pixels[p + 2];
                    let g = pixels[p + 1];
                    let b = pixels[p];
                    scratch.filtered_row[out_idx] = r.wrapping_sub(prev_r);
                    scratch.filtered_row[out_idx + 1] = g.wrapping_sub(prev_g);
                    scratch.filtered_row[out_idx + 2] = b.wrapping_sub(prev_b);
                    prev_r = r;
                    prev_g = g;
                    prev_b = b;
                    out_idx += 3;
                }
            }
        }
        zlib.write_all(&scratch.filtered_row)?;
    }

    let idat = zlib.finish()?;
    scratch.png_out.clear();
    scratch.png_out.reserve(64 + idat.len());
    scratch.png_out.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&dst_w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&dst_h.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // color type: RGB
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_png_chunk(&mut scratch.png_out, b"IHDR", &ihdr);
    write_png_chunk(&mut scratch.png_out, b"IDAT", &idat);
    write_png_chunk(&mut scratch.png_out, b"IEND", &[]);
    Ok((dst_w, dst_h))
}

#[cfg(test)]
fn downsample_and_encode_png(buf: &RawScreenBuffer<'_>, max_dim: u32) -> IdeResult<(Vec<u8>, u32, u32)> {
    let mut scratch = PngScratch::default();
    let (w, h) = downsample_and_encode_png_with_scratch(buf, max_dim, &mut scratch)?;
    Ok((scratch.png_out, w, h))
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc = Crc::new();
    crc.update(chunk_type);
    crc.update(data);
    out.extend_from_slice(&crc.sum().to_be_bytes());
}

/// Captures one framebuffer into `buf` via direct ADB TCP socket (zero subprocess spawn),
/// falling back to the `adb` CLI only when the direct socket cannot connect.
fn capture_into_buf(
    adb: &Path,
    serial: &str,
    raw_mode: bool,
    buf: &mut Vec<u8>,
    cancel: &CancellationToken,
) -> IdeResult<()> {
    let service = if raw_mode { "exec:screencap" } else { "exec:screencap -p" };
    if let Ok(mut stream) = adb_open_service(serial, service, Duration::from_millis(80)) {
        match read_stream_cancellable(&mut stream, buf, cancel, Instant::now() + SCREENCAP_TIMEOUT) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::Interrupted => return Ok(()),
            Err(e) if e.kind() == ErrorKind::TimedOut => {
                return Err(IdeError::unavailable("adb screencap timed out"));
            }
            Err(_) => {
                // Fall through to CLI fallback on unexpected socket error.
            }
        }
    }

    let mut cmd = Command::new(adb);
    if raw_mode {
        cmd.args(["-s", serial, "exec-out", "screencap"]);
    } else {
        cmd.args(["-s", serial, "exec-out", "screencap", "-p"]);
    }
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
    buf.clear();
    buf.extend_from_slice(&output.stdout);
    Ok(())
}

fn encode_screencap_frame(
    bytes: &[u8],
    raw_mode: bool,
    max_dim: u32,
    seq: u64,
    timestamp_us: u64,
    scratch: &mut PngScratch,
) -> IdeResult<Option<AndroidScreenFrame>> {
    if raw_mode {
        let Some(raw) = parse_raw_screencap(bytes) else {
            return Ok(None);
        };
        let (pw, ph) = downsample_and_encode_png_with_scratch(&raw, max_dim, scratch)?;
        let data_base64 = base64::engine::general_purpose::STANDARD.encode(&scratch.png_out);
        Ok(Some(AndroidScreenFrame {
            codec: AndroidFrameCodec::Png,
            data_base64,
            is_keyframe: true,
            h264_codec: None,
            h264_config_base64: None,
            timestamp_us,
            device_width: raw.width,
            device_height: raw.height,
            preview_width: pw,
            preview_height: ph,
            seq,
        }))
    } else {
        let Some((w, h)) = png_dimensions(bytes) else {
            return Ok(None);
        };
        let data_base64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(Some(AndroidScreenFrame {
            codec: AndroidFrameCodec::Png,
            data_base64,
            is_keyframe: true,
            h264_codec: None,
            h264_config_base64: None,
            timestamp_us,
            device_width: w,
            device_height: h,
            preview_width: w,
            preview_height: h,
            seq,
        }))
    }
}

// ---------------------------------------------------------------------------
// Tier 1: Hardware H.264 stream (`exec:screenrecord --output-format=h264 -`)
// ---------------------------------------------------------------------------

enum H264RunOutcome {
    /// Cancelled by the caller.
    Cancelled,
    /// Healthy stream ended (e.g. 180s time limit or rotation reset) — restart H.264.
    Restart,
    /// Device/emulator did not produce a usable H.264 stream — fall back to framebuffer mode.
    Fallback,
}

/// Ensures our mirror's own `screenrecord` PID is cleanly terminated on stop/pause/rotation so
/// MediaCodec encoder slots are never leaked on static screens (without touching user MP4 records).
struct ScreenrecordPidGuard<'a> {
    serial: &'a str,
    pid: Option<u32>,
}

impl Drop for ScreenrecordPidGuard<'_> {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            let _ =
                adb_exec_fast_text(self.serial, &format!("kill -INT {pid} 2>/dev/null"), Duration::from_millis(600));
        }
    }
}

/// Extracts an optional `OPENIDEA_SR_PID=<pid>\n` header printed before the raw Annex-B stream.
/// Returns `Some((pid, consumed_bytes))` once resolved, or `None` if more bytes are needed.
fn extract_screenrecord_pid(buf: &[u8]) -> Option<(Option<u32>, usize)> {
    if buf.len() >= 4 && (&buf[0..4] == b"\x00\x00\x00\x01" || &buf[0..3] == b"\x00\x00\x01") {
        return Some((None, 0));
    }
    if buf.starts_with(SCREENRECORD_PID_PREFIX) {
        if let Some(nl) = buf.iter().position(|&b| b == b'\n') {
            let pid_str = std::str::from_utf8(&buf[SCREENRECORD_PID_PREFIX.len()..nl]).ok()?.trim();
            let pid = pid_str.parse::<u32>().ok().filter(|&p| p > 0);
            return Some((pid, nl + 1));
        }
        return if buf.len() > 64 { Some((None, 0)) } else { None };
    }
    // Wait only while `buf` is still a prefix of `SCREENRECORD_PID_PREFIX`.
    if buf.len() < SCREENRECORD_PID_PREFIX.len() && SCREENRECORD_PID_PREFIX.starts_with(buf) {
        return None;
    }
    Some((None, 0))
}

fn run_h264_session(
    adb: &Path,
    serial: &str,
    max_dim: u32,
    cancel: &CancellationToken,
    started_at: Instant,
    seq: &mut u64,
    on_frame: &mut dyn FnMut(AndroidScreenFrame),
) -> H264RunOutcome {
    let Some((dev_w, dev_h)) = query_device_dimensions(adb, serial) else {
        return H264RunOutcome::Fallback;
    };
    let (enc_w, enc_h) = h264_target_dimensions(dev_w, dev_h, max_dim);
    let bitrate = h264_bitrate_for_dim(enc_w.max(enc_h));
    // `exec screenrecord` replaces the `sh` process with `screenrecord`, preserving `$$` as its PID.
    let service = format!(
        "exec:sh -c 'echo OPENIDEA_SR_PID=$$; exec screenrecord --output-format=h264 --bit-rate {bitrate} --size {enc_w}x{enc_h} -'"
    );

    let mut stream = match adb_open_service(serial, &service, H264_READ_TIMEOUT) {
        Ok(s) => s,
        Err(_) => return H264RunOutcome::Fallback,
    };

    let mut pid_guard = ScreenrecordPidGuard { serial, pid: None };
    let mut pid_header_buf = Vec::with_capacity(64);
    let mut pid_header_done = false;
    let mut assembler = H264StreamAssembler::new();
    let mut read_buf = [0u8; 65536];
    let mut units = Vec::with_capacity(8);
    let session_start = Instant::now();
    let mut emitted_h264_frames: u64 = 0;
    let mut sent_initial_snapshot = false;
    let seen_reset = current_reset_gen(serial);
    let seen_activity_at_start = current_activity_gen(serial);
    let mut last_activity_gen = seen_activity_at_start;
    let mut first_activity_at: Option<Instant> = None;
    let mut pending_orient_check_at: Option<Instant> = None;
    let mut last_orient_check = Instant::now();

    while !cancel.is_cancelled() {
        let now_reset = current_reset_gen(serial);
        if now_reset != seen_reset {
            // Brief settle so Android finishes applying the rotation before querying `cur=WxH`.
            drop(pid_guard);
            let _ = wait_with_wake(serial, current_activity_gen(serial), Duration::from_millis(220), cancel);
            return if cancel.is_cancelled() { H264RunOutcome::Cancelled } else { H264RunOutcome::Restart };
        }

        // Detect app-triggered or physical portrait <-> landscape changes after user interaction.
        let now_act = current_activity_gen(serial);
        if now_act != last_activity_gen {
            last_activity_gen = now_act;
            if emitted_h264_frames > 0 && last_orient_check.elapsed() >= ORIENTATION_CHECK_INTERVAL {
                pending_orient_check_at = Some(Instant::now() + ORIENTATION_CHECK_SETTLE);
            }
        }
        if let Some(check_at) = pending_orient_check_at
            && Instant::now() >= check_at
        {
            pending_orient_check_at = None;
            last_orient_check = Instant::now();
            if let Some((cur_w, cur_h)) = query_device_dimensions(adb, serial)
                && (cur_w > cur_h) != (dev_w > dev_h)
            {
                return H264RunOutcome::Restart;
            }
        }

        units.clear();
        match stream.read(&mut read_buf) {
            Ok(0) => {
                // Process already exited naturally; no kill needed.
                pid_guard.pid = None;
                assembler.flush_idle(&mut units);
                for unit in units.drain(..) {
                    emit_h264_unit(unit, dev_w, dev_h, enc_w, enc_h, started_at, seq, on_frame);
                    emitted_h264_frames += 1;
                }
                if emitted_h264_frames > 0 {
                    // Healthy stream ended cleanly (180s AOSP limit or `pkill -INT screenrecord`).
                    return H264RunOutcome::Restart;
                }
                return H264RunOutcome::Fallback;
            }
            Ok(n) => {
                let chunk = &read_buf[..n];
                if !pid_header_done {
                    pid_header_buf.extend_from_slice(chunk);
                    if let Some((pid, consumed)) = extract_screenrecord_pid(&pid_header_buf) {
                        pid_guard.pid = pid;
                        pid_header_done = true;
                        if consumed < pid_header_buf.len() {
                            assembler.push_bytes(&pid_header_buf[consumed..], &mut units);
                        }
                        pid_header_buf.clear();
                    }
                } else {
                    assembler.push_bytes(chunk, &mut units);
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                assembler.flush_idle(&mut units);
            }
            Err(_) => {
                return if emitted_h264_frames > 0 { H264RunOutcome::Restart } else { H264RunOutcome::Fallback };
            }
        }

        for unit in units.drain(..) {
            emit_h264_unit(unit, dev_w, dev_h, enc_w, enc_h, started_at, seq, on_frame);
            emitted_h264_frames += 1;
        }

        if emitted_h264_frames == 0 {
            let elapsed = session_start.elapsed();
            // If screen is completely static at launch, push one fast PNG snapshot so the user
            // sees the device immediately while waiting for the first H.264 keyframe.
            if !sent_initial_snapshot && elapsed >= H264_INITIAL_SNAPSHOT_GRACE {
                sent_initial_snapshot = true;
                let mut snap_buf = Vec::new();
                if capture_into_buf(adb, serial, true, &mut snap_buf, cancel).is_ok() && !snap_buf.is_empty() {
                    let mut scratch = PngScratch::default();
                    let next_seq = *seq + 1;
                    let ts = started_at.elapsed().as_micros() as u64;
                    if let Ok(Some(frame)) = encode_screencap_frame(
                        &snap_buf,
                        true,
                        max_dim.min(FALLBACK_PNG_MAX_DIM),
                        next_seq,
                        ts,
                        &mut scratch,
                    ) {
                        *seq = next_seq;
                        on_frame(frame);
                    }
                }
            }
            if !assembler.has_config() {
                if elapsed >= H264_STARTUP_TIMEOUT {
                    return H264RunOutcome::Fallback;
                }
            } else {
                // Healthy encoder on a completely static screen may have sent SPS/PPS and be
                // waiting for the next SurfaceFlinger frame; only fall back if it stays silent
                // even after user input occurs.
                if first_activity_at.is_none() && current_activity_gen(serial) != seen_activity_at_start {
                    first_activity_at = Some(Instant::now());
                }
                if let Some(act_at) = first_activity_at
                    && act_at.elapsed() >= H264_POST_ACTIVITY_TIMEOUT
                {
                    return H264RunOutcome::Fallback;
                }
            }
        }
    }

    H264RunOutcome::Cancelled
}

#[allow(clippy::too_many_arguments)]
fn emit_h264_unit(
    unit: H264AccessUnit,
    dev_w: u32,
    dev_h: u32,
    enc_w: u32,
    enc_h: u32,
    started_at: Instant,
    seq: &mut u64,
    on_frame: &mut dyn FnMut(AndroidScreenFrame),
) {
    *seq += 1;
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&unit.avcc_payload);
    on_frame(AndroidScreenFrame {
        codec: AndroidFrameCodec::H264Avcc,
        data_base64,
        is_keyframe: unit.is_keyframe,
        h264_codec: unit.codec,
        h264_config_base64: unit.avcc_config_base64,
        timestamp_us: started_at.elapsed().as_micros() as u64,
        device_width: dev_w,
        device_height: dev_h,
        preview_width: enc_w,
        preview_height: enc_h,
        seq: *seq,
    });
}

// ---------------------------------------------------------------------------
// Tier 2: Pipelined Direct-Socket Framebuffer Fallback
// ---------------------------------------------------------------------------

enum CapturePacket {
    Frame { bytes: Vec<u8>, raw_mode: bool },
    Error(IdeError),
}

fn stream_framebuffer_fallback(
    adb: &Path,
    serial: &str,
    max_dim: u32,
    cancel: &CancellationToken,
    started_at: Instant,
    seq: &mut u64,
    on_frame: &mut dyn FnMut(AndroidScreenFrame),
) -> IdeResult<()> {
    let png_max_dim = max_dim.min(FALLBACK_PNG_MAX_DIM);
    let raw_mode = AtomicBool::new(true);
    let (frame_tx, frame_rx) = mpsc::sync_channel::<CapturePacket>(1);
    let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(2);
    let _ = recycle_tx.send(Vec::new());
    let _ = recycle_tx.send(Vec::new());

    std::thread::scope(|scope| {
        let raw_mode_ref = &raw_mode;
        let capture_recycle_tx = recycle_tx.clone();
        let capture_handle = scope.spawn(move || {
            let mut last_hash: Option<u64> = None;
            let mut idle_streak: u32 = 0;
            let mut error_streak: u32 = 0;
            let mut seen_gen = current_activity_gen(serial);

            while !cancel.is_cancelled() {
                let mut buf = recycle_rx.recv().unwrap_or_default();
                let is_raw = raw_mode_ref.load(Ordering::Relaxed);
                match capture_into_buf(adb, serial, is_raw, &mut buf, cancel) {
                    Ok(()) if !buf.is_empty() => {
                        error_streak = 0;
                    }
                    Ok(()) => {
                        let _ = capture_recycle_tx.try_send(buf);
                        if cancel.is_cancelled() {
                            break;
                        }
                        error_streak += 1;
                        if error_streak >= 3 {
                            let _ = frame_tx.send(CapturePacket::Error(IdeError::unavailable(
                                "Device returned empty screen frames",
                            )));
                            break;
                        }
                        seen_gen = wait_with_wake(serial, seen_gen, Duration::from_millis(180), cancel);
                        continue;
                    }
                    Err(e) => {
                        let _ = capture_recycle_tx.try_send(buf);
                        if cancel.is_cancelled() {
                            break;
                        }
                        error_streak += 1;
                        if error_streak >= 3 {
                            let _ = frame_tx.send(CapturePacket::Error(e));
                            break;
                        }
                        seen_gen = wait_with_wake(serial, seen_gen, Duration::from_millis(220), cancel);
                        continue;
                    }
                }

                if cancel.is_cancelled() {
                    break;
                }

                let frame_hash = sampled_hash(&buf);
                if last_hash == Some(frame_hash) {
                    let _ = capture_recycle_tx.try_send(buf);
                    idle_streak = idle_streak.saturating_add(1);
                    let wait_ms = match idle_streak {
                        1..=3 => 40,
                        4..=8 => 90,
                        _ => 180,
                    };
                    seen_gen = wait_with_wake(serial, seen_gen, Duration::from_millis(wait_ms), cancel);
                    continue;
                }

                last_hash = Some(frame_hash);
                idle_streak = 0;
                seen_gen = current_activity_gen(serial);
                if frame_tx.send(CapturePacket::Frame { bytes: buf, raw_mode: is_raw }).is_err() {
                    break;
                }
            }
        });

        let mut scratch = PngScratch::default();
        let mut png_error_streak: u32 = 0;
        let mut result: IdeResult<()> = Ok(());

        while let Ok(packet) = frame_rx.recv() {
            if cancel.is_cancelled() {
                break;
            }
            match packet {
                CapturePacket::Error(e) => {
                    result = Err(e);
                    break;
                }
                CapturePacket::Frame { bytes, raw_mode: is_raw } => {
                    let next_seq = *seq + 1;
                    let ts = started_at.elapsed().as_micros() as u64;
                    let encoded = encode_screencap_frame(&bytes, is_raw, png_max_dim, next_seq, ts, &mut scratch);
                    // Return the large raw buffer immediately so the capture thread reuses it.
                    let _ = recycle_tx.try_send(bytes);

                    match encoded {
                        Ok(Some(frame)) => {
                            png_error_streak = 0;
                            *seq = next_seq;
                            on_frame(frame);
                        }
                        Ok(None) => {
                            if is_raw {
                                // Unsupported raw pixel format or mangled stream; switch to `-p`.
                                raw_mode.store(false, Ordering::Relaxed);
                            } else {
                                png_error_streak += 1;
                                if png_error_streak >= 3 {
                                    result = Err(IdeError::unavailable("Device did not return a valid PNG frame"));
                                    break;
                                }
                            }
                        }
                        Err(e) => {
                            result = Err(e);
                            break;
                        }
                    }
                }
            }
        }

        // Drop receiver to unblock any pending `frame_tx.send` before joining capture thread.
        drop(frame_rx);
        let _ = capture_handle.join();
        result
    })
}

/// Streams live screen frames from `serial` into `on_frame` until `cancel` triggers.
/// When `prefer_h264` is true (default), attempts hardware-encoded H.264 streaming first and
/// transparently falls back to the pipelined framebuffer mirror if unavailable.
pub fn stream_device_screen(
    serial: &str,
    max_dim: Option<u32>,
    prefer_h264: bool,
    cancel: &CancellationToken,
    sdk_root: Option<&Path>,
    on_frame: &mut dyn FnMut(AndroidScreenFrame),
) -> IdeResult<()> {
    let adb = resolve_adb(sdk_root)?;
    let max_dim = max_dim.unwrap_or(DEFAULT_MAX_DIM).clamp(MIN_MAX_DIM, MAX_MAX_DIM);
    let started_at = Instant::now();
    let mut seq: u64 = 0;

    // Pre-warm the persistent InputAgent daemon in the background so drags & clicks are instant.
    crate::warm_input_session(serial, sdk_root);

    if prefer_h264 {
        let mut quick_restarts = 0u32;
        while !cancel.is_cancelled() {
            let attempt_started = Instant::now();
            match run_h264_session(&adb, serial, max_dim, cancel, started_at, &mut seq, on_frame) {
                H264RunOutcome::Cancelled => return Ok(()),
                H264RunOutcome::Restart => {
                    if attempt_started.elapsed() < Duration::from_secs(3) {
                        quick_restarts += 1;
                        if quick_restarts >= 2 {
                            break;
                        }
                        let _ =
                            wait_with_wake(serial, current_activity_gen(serial), Duration::from_millis(120), cancel);
                    } else {
                        quick_restarts = 0;
                    }
                }
                H264RunOutcome::Fallback => break,
            }
        }
    }

    if cancel.is_cancelled() {
        return Ok(());
    }

    stream_framebuffer_fallback(&adb, serial, max_dim, cancel, started_at, &mut seq, on_frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_16_byte_and_12_byte_raw_screencap_and_encodes_valid_png() {
        let (w, h) = (8u32, 4u32);
        let mut raw = Vec::new();
        raw.extend_from_slice(&w.to_le_bytes());
        raw.extend_from_slice(&h.to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes()); // RGBA_8888
        raw.extend_from_slice(&0u32.to_le_bytes()); // colorspace
        for y in 0..h {
            for x in 0..w {
                raw.extend_from_slice(&[(x * 20) as u8, (y * 50) as u8, 128, 255]);
            }
        }

        let buf = parse_raw_screencap(&raw).expect("valid 16-byte raw screencap");
        assert_eq!((buf.width, buf.height), (8, 4));
        let (png, pw, ph) = downsample_and_encode_png(&buf, 4).unwrap();
        assert_eq!((pw, ph), (4, 2));
        assert_eq!(png_dimensions(&png), Some((4, 2)));
        assert!(png.starts_with(&PNG_SIGNATURE));
        assert!(png.ends_with(b"IEND\xaeB`\x82"));

        // 12-byte legacy header also parses.
        let mut legacy = Vec::new();
        legacy.extend_from_slice(&raw[0..12]);
        legacy.extend_from_slice(&raw[16..]);
        assert!(parse_raw_screencap(&legacy).is_some());
    }

    #[test]
    fn sampled_hash_detects_pixel_changes() {
        let mut a = vec![10u8; 4096];
        let b = a.clone();
        assert_eq!(sampled_hash(&a), sampled_hash(&b));
        a[0] = 99;
        assert_ne!(sampled_hash(&a), sampled_hash(&b));
    }

    #[test]
    fn parses_display_dimensions_and_aligns_h264_size_to_16() {
        let dumpsys = "Display: mDisplayId=0\n  init=1080x2400 420dpi cur=2400x1080 app=2200x1080";
        assert_eq!(parse_display_dimensions(dumpsys), Some((2400, 1080)));

        let wm = "Physical size: 1080x2400\nOverride size: 720x1600\n";
        assert_eq!(parse_display_dimensions(wm), Some((720, 1600)));

        let (ew, eh) = h264_target_dimensions(1080, 2400, 960);
        assert_eq!((ew, eh), (432, 960));
        assert_eq!(ew % 16, 0);
        assert_eq!(eh % 16, 0);

        let (ew2, eh2) = h264_target_dimensions(1440, 3120, 720);
        assert_eq!(ew2 % 16, 0);
        assert_eq!(eh2 % 16, 0);
        assert!(ew2 <= 1440 && eh2 <= 720);
    }

    #[test]
    fn assembles_annexb_h264_into_avcc_keyframes_and_deltas() {
        let sps = [0x67, 0x42, 0xC0, 0x1F, 0xDA, 0x01];
        let pps = [0x68, 0xCE, 0x3C, 0x80];
        // IDR slice with first_mb_in_slice = 0 (byte 1 MSB = 1 -> 0x88)
        let idr = [0x65, 0x88, 0x84, 0x21, 0xAA];
        // P-frame slice 1 (first_mb_in_slice = 0 -> 0x9A) and slice 2 (continuation -> 0x12)
        let p_slice_1 = [0x41, 0x9A, 0x11, 0x22];
        let p_slice_2 = [0x41, 0x12, 0x33, 0x44];

        let mut stream = Vec::new();
        // Leading P-frame before SPS/PPS/IDR must be dropped (WKWebView requires keyframe first).
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&p_slice_1);
        // SPS + PPS + IDR (mixing 4-byte and 3-byte start codes).
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&sps);
        stream.extend_from_slice(&[0, 0, 1]);
        stream.extend_from_slice(&pps);
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&idr);
        // Two-slice P-frame.
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&p_slice_1);
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&p_slice_2);

        let mut asm = H264StreamAssembler::new();
        let mut out = Vec::new();
        // Feed in small fragmented chunks to exercise cross-read start-code splitting.
        for chunk in stream.chunks(5) {
            asm.push_bytes(chunk, &mut out);
        }
        asm.flush_idle(&mut out);

        assert_eq!(out.len(), 2);
        assert!(out[0].is_keyframe);
        assert_eq!(out[0].codec.as_deref(), Some("avc1.42C01F"));
        let avcc_bytes =
            base64::engine::general_purpose::STANDARD.decode(out[0].avcc_config_base64.as_ref().unwrap()).unwrap();
        assert_eq!(&avcc_bytes[0..6], &[1, 0x42, 0xC0, 0x1F, 0xFF, 0xE1]);
        assert_eq!(&out[0].avcc_payload[0..4], &(idr.len() as u32).to_be_bytes());
        assert_eq!(&out[0].avcc_payload[4..], &idr);

        assert!(!out[1].is_keyframe);
        assert!(out[1].codec.is_none());
        let mut expected_p = Vec::new();
        expected_p.extend_from_slice(&(p_slice_1.len() as u32).to_be_bytes());
        expected_p.extend_from_slice(&p_slice_1);
        expected_p.extend_from_slice(&(p_slice_2.len() as u32).to_be_bytes());
        expected_p.extend_from_slice(&p_slice_2);
        assert_eq!(out[1].avcc_payload, expected_p);
    }

    #[test]
    fn extracts_optional_screenrecord_pid_prefix_before_annexb_stream() {
        assert_eq!(extract_screenrecord_pid(b"OPENIDEA_SR_"), None);
        assert_eq!(extract_screenrecord_pid(b"OPENIDEA_SR_PID=4219\n\x00\x00\x00\x01"), Some((Some(4219), 21)));
        assert_eq!(extract_screenrecord_pid(b"\x00\x00\x00\x01\x67"), Some((None, 0)));
    }
}
