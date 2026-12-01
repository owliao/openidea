//! Live Android device screen mirroring over `adb exec-out screencap` with zero external
//! dependencies (no scrcpy/ffmpeg required).
//!
//! Captures raw RGBA framebuffers directly from Android (skipping Android's slow CPU PNG
//! compression), hashes frames to avoid redundant work on idle screens, downsamples in Rust,
//! encodes compact Sub-filtered RGB PNGs with `flate2::Compression::fast()`, and streams frames
//! over a callback until cancelled. Falls back seamlessly to `screencap -p` on exotic pixel
//! formats.

use crate::{adb_executable, adb_in_sdk, png_dimensions};
use base64::Engine as _;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use ide_core::process::prepare;
use ide_core::{CancellationToken, IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::Duration;

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const DEFAULT_MAX_DIM: u32 = 960;
const MIN_MAX_DIM: u32 = 240;
const MAX_MAX_DIM: u32 = 1600;

/// One captured screen frame delivered to the live preview viewport.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidScreenFrame {
    /// Standard base64-encoded PNG bytes (without `data:` prefix).
    pub png_base64: String,
    /// Native device width in pixels (used to map pointer events back to exact device coords).
    pub device_width: u32,
    /// Native device height in pixels.
    pub device_height: u32,
    /// Encoded preview image width in pixels.
    pub preview_width: u32,
    /// Encoded preview image height in pixels.
    pub preview_height: u32,
    /// Monotonically increasing frame counter.
    pub seq: u64,
}

static MIRROR_WAKE: LazyLock<(Mutex<HashMap<String, u64>>, Condvar)> =
    LazyLock::new(|| (Mutex::new(HashMap::new()), Condvar::new()));

/// Signals any active live mirror stream for `serial` that user input just occurred so it wakes
/// immediately from idle backoff and captures the updated screen without delay.
pub fn notify_mirror_activity(serial: &str) {
    let (lock, cvar) = &*MIRROR_WAKE;
    if let Ok(mut map) = lock.lock() {
        let entry = map.entry(serial.to_owned()).or_insert(0);
        *entry = entry.wrapping_add(1);
        cvar.notify_all();
    }
}

fn current_activity_gen(serial: &str) -> u64 {
    let (lock, _) = &*MIRROR_WAKE;
    lock.lock().ok().and_then(|m| m.get(serial).copied()).unwrap_or(0)
}

fn wait_with_wake(serial: &str, seen_gen: u64, duration: Duration, cancel: &CancellationToken) -> u64 {
    let (lock, cvar) = &*MIRROR_WAKE;
    let deadline = std::time::Instant::now() + duration;
    let Ok(mut guard) = lock.lock() else {
        return seen_gen;
    };
    loop {
        if cancel.is_cancelled() {
            return seen_gen;
        }
        let now_gen = guard.get(serial).copied().unwrap_or(0);
        if now_gen != seen_gen {
            return now_gen;
        }
        let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
            return now_gen;
        };
        let step = rem.min(Duration::from_millis(40));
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

fn target_dimensions(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_dim {
        return (width, height);
    }
    let dst_w = ((width as u64 * max_dim as u64) / longest as u64).max(1) as u32;
    let dst_h = ((height as u64 * max_dim as u64) / longest as u64).max(1) as u32;
    (dst_w, dst_h)
}

/// Downsamples a raw Android RGBA/BGRA framebuffer and encodes a fast Sub-filtered RGB PNG.
fn downsample_and_encode_png(buf: &RawScreenBuffer<'_>, max_dim: u32) -> IdeResult<(Vec<u8>, u32, u32)> {
    let (dst_w, dst_h) = target_dimensions(buf.width, buf.height, max_dim);
    let src_w = buf.width as usize;
    let src_h = buf.height as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;

    // Precompute source X indices for fast inner scanline loop.
    let x_map: Vec<usize> = (0..dw).map(|x| ((x * src_w) / dw) * 4).collect();
    let row_bytes = 1 + dw * 3;
    let mut filtered_row = vec![0u8; row_bytes];
    let mut zlib = ZlibEncoder::new(Vec::with_capacity(dw * dh / 4), Compression::fast());

    for y in 0..dh {
        let src_y = (y * src_h) / dh;
        let row_offset = src_y * src_w * 4;
        filtered_row[0] = 1; // PNG Filter type 1 (Sub): compresses flat UI areas dramatically better.
        let mut prev_r = 0u8;
        let mut prev_g = 0u8;
        let mut prev_b = 0u8;
        let mut out_idx = 1;
        for &sx in &x_map {
            let p = row_offset + sx;
            let (r, g, b) = match buf.order {
                PixelOrder::Rgba => (buf.pixels[p], buf.pixels[p + 1], buf.pixels[p + 2]),
                PixelOrder::Bgra => (buf.pixels[p + 2], buf.pixels[p + 1], buf.pixels[p]),
            };
            filtered_row[out_idx] = r.wrapping_sub(prev_r);
            filtered_row[out_idx + 1] = g.wrapping_sub(prev_g);
            filtered_row[out_idx + 2] = b.wrapping_sub(prev_b);
            prev_r = r;
            prev_g = g;
            prev_b = b;
            out_idx += 3;
        }
        zlib.write_all(&filtered_row)?;
    }

    let idat = zlib.finish()?;
    let mut png = Vec::with_capacity(64 + idat.len());
    png.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&dst_w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&dst_h.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // color type: RGB
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &idat);
    write_png_chunk(&mut png, b"IEND", &[]);
    Ok((png, dst_w, dst_h))
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_png(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

static CRC32_TABLE: LazyLock<[u32; 256]> = LazyLock::new(|| {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if (c & 1) != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    table
});

fn crc32_png(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let table = &*CRC32_TABLE;
    let mut crc = 0xffff_ffffu32;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc = table[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

fn capture_once(adb: &Path, serial: &str, raw_mode: bool) -> IdeResult<Vec<u8>> {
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
    Ok(output.stdout)
}

/// Streams live downsampled PNG frames from `serial` into `on_frame` until `cancel` triggers.
pub fn stream_device_screen(
    serial: &str,
    max_dim: Option<u32>,
    cancel: &CancellationToken,
    sdk_root: Option<&Path>,
    on_frame: &mut dyn FnMut(AndroidScreenFrame),
) -> IdeResult<()> {
    let adb = resolve_adb(sdk_root)?;
    let max_dim = max_dim.unwrap_or(DEFAULT_MAX_DIM).clamp(MIN_MAX_DIM, MAX_MAX_DIM);
    let mut raw_mode = true;
    let mut last_hash: Option<u64> = None;
    let mut seq: u64 = 0;
    let mut idle_streak: u32 = 0;
    let mut error_streak: u32 = 0;
    let mut seen_gen = current_activity_gen(serial);

    while !cancel.is_cancelled() {
        let bytes = match capture_once(&adb, serial, raw_mode) {
            Ok(b) if !b.is_empty() => {
                error_streak = 0;
                b
            }
            Ok(_) => {
                error_streak += 1;
                if error_streak >= 3 {
                    return Err(IdeError::unavailable("Device returned empty screen frames"));
                }
                seen_gen = wait_with_wake(serial, seen_gen, Duration::from_millis(200), cancel);
                continue;
            }
            Err(e) => {
                error_streak += 1;
                if error_streak >= 3 {
                    return Err(e);
                }
                seen_gen = wait_with_wake(serial, seen_gen, Duration::from_millis(250), cancel);
                continue;
            }
        };

        if cancel.is_cancelled() {
            break;
        }

        let frame_hash = sampled_hash(&bytes);
        if last_hash == Some(frame_hash) {
            idle_streak = idle_streak.saturating_add(1);
            let wait_ms = match idle_streak {
                1..=3 => 60,
                4..=8 => 120,
                _ => 220,
            };
            seen_gen = wait_with_wake(serial, seen_gen, Duration::from_millis(wait_ms), cancel);
            continue;
        }

        let frame = if raw_mode {
            if let Some(raw) = parse_raw_screencap(&bytes) {
                let (png, pw, ph) = downsample_and_encode_png(&raw, max_dim)?;
                let png_base64 = base64::engine::general_purpose::STANDARD.encode(&png);
                seq += 1;
                AndroidScreenFrame {
                    png_base64,
                    device_width: raw.width,
                    device_height: raw.height,
                    preview_width: pw,
                    preview_height: ph,
                    seq,
                }
            } else {
                // Device uses an unsupported raw pixel format or mangled stream; switch to `-p`.
                raw_mode = false;
                continue;
            }
        } else {
            let Some((w, h)) = png_dimensions(&bytes) else {
                error_streak += 1;
                if error_streak >= 3 {
                    return Err(IdeError::unavailable("Device did not return a valid PNG frame"));
                }
                continue;
            };
            let png_base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            seq += 1;
            AndroidScreenFrame {
                png_base64,
                device_width: w,
                device_height: h,
                preview_width: w,
                preview_height: h,
                seq,
            }
        };

        last_hash = Some(frame_hash);
        idle_streak = 0;
        seen_gen = current_activity_gen(serial);
        on_frame(frame);
        // Brief yield keeps adb & UI responsive while sustaining ~10-15 FPS on active screens.
        seen_gen = wait_with_wake(serial, seen_gen, Duration::from_millis(25), cancel);
    }

    Ok(())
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
}
