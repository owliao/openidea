//! Lightweight Android Layout Inspector: captures a device screenshot + `uiautomator dump`
//! hierarchy (works for both classic Views and Jetpack Compose Semantics with zero app
//! instrumentation), plus basic UI interaction helpers (`input tap` / `input text`) reused by
//! MCP Android Agent tools.

use crate::{adb_executable, adb_in_sdk, process};
use ide_core::process::prepare;
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const INSPECT_TIMEOUT: Duration = Duration::from_secs(25);
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
const REMOTE_DUMP_PATH: &str = "/sdcard/openidea_ui_dump.xml";

/// A single node in the Android UI hierarchy tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidUiNode {
    pub id: u32,
    pub class_name: String,
    pub resource_id: String,
    pub text: String,
    pub content_desc: String,
    pub package_name: String,
    pub clickable: bool,
    pub enabled: bool,
    pub focused: bool,
    /// `[left, top, right, bottom]` in device pixels.
    pub bounds: [i32; 4],
    pub children: Vec<AndroidUiNode>,
}

/// Combined screenshot + UI hierarchy snapshot for Layout Inspector.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidUiSnapshot {
    pub serial: String,
    /// Standard base64-encoded PNG bytes (without `data:` prefix).
    pub screenshot_base64: String,
    pub width: u32,
    pub height: u32,
    pub root: Option<AndroidUiNode>,
}

fn resolve_adb(sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| IdeError::unavailable("adb was not found: install Android SDK platform-tools"))
}

/// Captures both PNG screenshot and `uiautomator` UI hierarchy tree from `serial`.
pub fn adb_ui_snapshot(serial: &str, sdk_root: Option<&Path>) -> IdeResult<AndroidUiSnapshot> {
    let adb = resolve_adb(sdk_root)?;

    // 1. Capture PNG screenshot bytes.
    let mut cap_cmd = Command::new(&adb);
    cap_cmd.args(["-s", serial, "exec-out", "screencap", "-p"]);
    cap_cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let cap_out = prepare(&mut cap_cmd).output()?;
    if !cap_out.status.success() || !cap_out.stdout.starts_with(PNG_MAGIC) {
        let err = String::from_utf8_lossy(&cap_out.stderr).trim().to_owned();
        return Err(IdeError::unavailable(if err.is_empty() {
            "Failed to capture device screenshot".to_owned()
        } else {
            err
        }));
    }
    let (width, height) = png_dimensions(&cap_out.stdout).unwrap_or((1080, 2400));
    let screenshot_base64 = encode_base64(&cap_out.stdout);

    // 2. Dump UI hierarchy XML.
    let root = adb_dump_ui_tree(serial, sdk_root).ok().flatten();

    Ok(AndroidUiSnapshot { serial: serial.to_owned(), screenshot_base64, width, height, root })
}

/// Captures only the `uiautomator` UI hierarchy tree from `serial`.
pub fn adb_dump_ui_tree(serial: &str, sdk_root: Option<&Path>) -> IdeResult<Option<AndroidUiNode>> {
    let adb = resolve_adb(sdk_root)?;
    let mut dump_cmd = Command::new(&adb);
    dump_cmd.args(["-s", serial, "shell", "uiautomator", "dump", REMOTE_DUMP_PATH]);
    let dump_out = process::run(dump_cmd, INSPECT_TIMEOUT, None)?;
    if !dump_out.success {
        return Err(IdeError::unavailable(format!("uiautomator dump failed: {}", dump_out.stderr.trim())));
    }

    let mut read_cmd = Command::new(&adb);
    read_cmd.args(["-s", serial, "exec-out", "cat", REMOTE_DUMP_PATH]);
    let xml_out = process::run(read_cmd, INSPECT_TIMEOUT, None)?;

    let mut rm_cmd = Command::new(&adb);
    rm_cmd.args(["-s", serial, "shell", "rm", "-f", REMOTE_DUMP_PATH]);
    let _ = process::run(rm_cmd, Duration::from_secs(5), None);

    if !xml_out.success {
        return Err(IdeError::unavailable("Could not read uiautomator XML dump from device"));
    }
    Ok(parse_uiautomator_xml(&xml_out.stdout))
}

/// Sends a touch tap at `(x, y)` pixels on `serial`.
pub fn adb_ui_tap(serial: &str, x: i32, y: i32, sdk_root: Option<&Path>) -> IdeResult<()> {
    if sdk_root.is_none()
        && let Ok(Some(out)) = crate::mirror::adb_exec_fast_text(serial, &format!("input tap {x} {y}"), INSPECT_TIMEOUT)
        && out.trim().is_empty()
    {
        crate::notify_mirror_activity(serial);
        return Ok(());
    }
    let adb = resolve_adb(sdk_root)?;
    let (xs, ys) = (x.to_string(), y.to_string());
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "input", "tap", &xs, &ys]);
    let out = process::run(cmd, INSPECT_TIMEOUT, None)?;
    if out.success {
        crate::notify_mirror_activity(serial);
        Ok(())
    } else {
        Err(IdeError::unavailable(format!("input tap failed: {}", out.stderr.trim())))
    }
}

/// Sends a swipe gesture from `(x1, y1)` to `(x2, y2)` over `duration_ms` on `serial`.
pub fn adb_ui_swipe(
    serial: &str,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    duration_ms: u32,
    sdk_root: Option<&Path>,
) -> IdeResult<()> {
    if sdk_root.is_none()
        && let Ok(Some(out)) = crate::mirror::adb_exec_fast_text(
            serial,
            &format!("input swipe {x1} {y1} {x2} {y2} {duration_ms}"),
            INSPECT_TIMEOUT,
        )
        && out.trim().is_empty()
    {
        crate::notify_mirror_activity(serial);
        return Ok(());
    }
    let adb = resolve_adb(sdk_root)?;
    let (a, b, c, d, ms) = (x1.to_string(), y1.to_string(), x2.to_string(), y2.to_string(), duration_ms.to_string());
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "input", "swipe", &a, &b, &c, &d, &ms]);
    let out = process::run(cmd, INSPECT_TIMEOUT, None)?;
    if out.success {
        crate::notify_mirror_activity(serial);
        Ok(())
    } else {
        Err(IdeError::unavailable(format!("input swipe failed: {}", out.stderr.trim())))
    }
}

/// Types ASCII text into the focused input field on `serial` via `adb shell input text`.
pub fn adb_ui_input_text(serial: &str, text: &str, sdk_root: Option<&Path>) -> IdeResult<()> {
    let adb = resolve_adb(sdk_root)?;
    // Android `input text` treats `%s` as space and requires escaping shell metacharacters.
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            continue;
        }
        if ch == ' ' {
            escaped.push_str("%s");
        } else if matches!(ch, '"' | '\'' | '\\' | '&' | ';' | '|' | '<' | '>' | '(' | ')' | '$' | '`' | '*' | '?') {
            escaped.push('\\');
            escaped.push(ch);
        } else {
            escaped.push(ch);
        }
    }
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "input", "text", &escaped]);
    let out = process::run(cmd, INSPECT_TIMEOUT, None)?;
    if out.success {
        crate::notify_mirror_activity(serial);
        Ok(())
    } else {
        Err(IdeError::unavailable(format!("input text failed: {}", out.stderr.trim())))
    }
}

/// Parses `uiautomator dump` XML into a tree of [`AndroidUiNode`]s.
pub fn parse_uiautomator_xml(xml: &str) -> Option<AndroidUiNode> {
    let mut stack: Vec<AndroidUiNode> = Vec::new();
    let mut roots: Vec<AndroidUiNode> = Vec::new();
    let mut next_id = 1u32;
    let mut i = 0;

    while let Some(lt_rel) = xml[i..].find('<') {
        let start = i + lt_rel;
        let Some(gt_rel) = xml[start..].find('>') else { break };
        let end = start + gt_rel;
        let raw = xml[start + 1..end].trim();

        if raw.starts_with("/node") {
            if let Some(finished) = stack.pop() {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(finished);
                } else {
                    roots.push(finished);
                }
            }
        } else if let Some(rest) = raw.strip_prefix("node")
            && rest.as_bytes().first().is_some_and(u8::is_ascii_whitespace)
        {
            let self_closing = raw.ends_with('/');
            let node = AndroidUiNode {
                id: next_id,
                class_name: attr(rest, "class").unwrap_or_default(),
                resource_id: attr(rest, "resource-id").unwrap_or_default(),
                text: attr(rest, "text").unwrap_or_default(),
                content_desc: attr(rest, "content-desc").unwrap_or_default(),
                package_name: attr(rest, "package").unwrap_or_default(),
                clickable: attr(rest, "clickable").as_deref() == Some("true"),
                enabled: attr(rest, "enabled").as_deref() == Some("true"),
                focused: attr(rest, "focused").as_deref() == Some("true"),
                bounds: parse_bounds(attr(rest, "bounds").as_deref().unwrap_or("")),
                children: Vec::new(),
            };
            next_id += 1;
            if self_closing {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    roots.push(node);
                }
            } else {
                stack.push(node);
            }
        }

        i = end + 1;
    }

    while let Some(finished) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }

    match roots.len() {
        0 => None,
        1 => roots.into_iter().next(),
        _ => {
            let bounds = roots.iter().fold([i32::MAX, i32::MAX, 0, 0], |acc, n| {
                [acc[0].min(n.bounds[0]), acc[1].min(n.bounds[1]), acc[2].max(n.bounds[2]), acc[3].max(n.bounds[3])]
            });
            Some(AndroidUiNode {
                id: 0,
                class_name: "hierarchy".to_owned(),
                resource_id: String::new(),
                text: String::new(),
                content_desc: String::new(),
                package_name: String::new(),
                clickable: false,
                enabled: true,
                focused: false,
                bounds,
                children: roots,
            })
        }
    }
}

/// Parses `[left,top][right,bottom]` into `[left, top, right, bottom]`.
pub fn parse_bounds(raw: &str) -> [i32; 4] {
    let nums: Vec<i32> =
        raw.split(['[', ']', ',']).filter(|s| !s.is_empty()).filter_map(|s| s.parse::<i32>().ok()).collect();
    if nums.len() == 4 { [nums[0], nums[1], nums[2], nums[3]] } else { [0, 0, 0, 0] }
}

pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || !bytes.starts_with(PNG_MAGIC) {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((w, h))
}

pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3F) as usize] as char } else { '=' });
    }
    out
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let needle = format!("{name}=");
    let mut from = 0;
    while let Some(rel) = tag[from..].find(&needle) {
        let pos = from + rel;
        if pos == 0 || bytes[pos - 1].is_ascii_whitespace() {
            let after_eq = pos + needle.len();
            let quote = *bytes.get(after_eq)?;
            if quote == b'"' || quote == b'\'' {
                let val_start = after_eq + 1;
                let end_rel = tag[val_start..].find(quote as char)?;
                let raw = &tag[val_start..val_start + end_rel];
                return Some(
                    raw.replace("&quot;", "\"")
                        .replace("&apos;", "'")
                        .replace("&lt;", "<")
                        .replace("&gt;", ">")
                        .replace("&amp;", "&"),
                );
            }
        }
        from = pos + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uiautomator_xml_hierarchy_and_bounds() {
        let xml = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<hierarchy rotation="0">
  <node index="0" text="" resource-id="" class="android.widget.FrameLayout" package="com.example" content-desc="" clickable="false" enabled="true" focused="false" bounds="[0,0][1080,2400]">
    <node index="0" text="Hello &amp; Welcome" resource-id="com.example:id/greeting" class="android.widget.TextView" package="com.example" content-desc="Greeting" clickable="true" enabled="true" focused="false" bounds="[48,120][600,200]" />
  </node>
</hierarchy>"#;
        let root = parse_uiautomator_xml(xml).unwrap();
        assert_eq!(root.class_name, "android.widget.FrameLayout");
        assert_eq!(root.bounds, [0, 0, 1080, 2400]);
        assert_eq!(root.children.len(), 1);
        let child = &root.children[0];
        assert_eq!(child.resource_id, "com.example:id/greeting");
        assert_eq!(child.text, "Hello & Welcome");
        assert!(child.clickable);
        assert_eq!(child.bounds, [48, 120, 600, 200]);
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
    }
}
