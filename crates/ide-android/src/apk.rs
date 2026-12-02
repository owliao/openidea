//! Pure-Rust APK / AAB analyzer: ZIP size breakdown, DEX 65K method/package statistics, Android
//! Binary XML (AXML) `AndroidManifest.xml` decoding, and APK-to-APK size diffing.
//!
//! Reads only files on disk (never executes external tools), so it is safe in restricted mode
//! (`trust = always`).

use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zip::ZipArchive;

/// Full analysis summary of an `.apk` or `.aab` archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ApkAnalysis {
    pub path: String,
    pub is_aab: bool,
    pub file_size: u64,
    pub total_raw_size: u64,
    pub total_compressed_size: u64,
    pub entry_count: u32,
    pub categories: Vec<ApkCategorySummary>,
    pub entries: Vec<ApkEntry>,
    pub dex_files: Vec<ApkDexSummary>,
    pub manifest: ApkManifestSummary,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ApkCategorySummary {
    pub category: String,
    pub raw_size: u64,
    pub compressed_size: u64,
    pub file_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ApkEntry {
    pub path: String,
    pub category: String,
    pub raw_size: u64,
    pub compressed_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ApkDexSummary {
    pub name: String,
    pub raw_size: u64,
    pub method_count: u32,
    pub class_count: u32,
    pub field_count: u32,
    pub string_count: u32,
    pub packages: Vec<ApkDexPackage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ApkDexPackage {
    pub name: String,
    pub class_count: u32,
    pub method_count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ApkManifestSummary {
    pub package_name: Option<String>,
    pub version_name: Option<String>,
    pub version_code: Option<String>,
    pub min_sdk: Option<String>,
    pub target_sdk: Option<String>,
    pub permissions: Vec<String>,
    pub xml: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ApkDiff {
    pub old_path: String,
    pub new_path: String,
    pub old_size: u64,
    pub new_size: u64,
    pub size_delta: i64,
    pub entries: Vec<ApkDiffEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ApkDiffEntry {
    pub path: String,
    pub old_size: u64,
    pub new_size: u64,
    pub delta: i64,
    /// `"added"`, `"removed"`, or `"modified"`.
    pub status: String,
}

fn classify_entry(path: &str) -> &'static str {
    if path.ends_with(".dex") {
        "dex"
    } else if path.starts_with("lib/") || path.contains("/lib/") || path.ends_with(".so") {
        "lib"
    } else if path == "AndroidManifest.xml" || path.ends_with("/manifest/AndroidManifest.xml") {
        "manifest"
    } else if path.starts_with("res/") || path.contains("/res/") || path == "resources.arsc" || path.ends_with(".pb") {
        "res"
    } else if path.starts_with("assets/") || path.contains("/assets/") {
        "assets"
    } else if path.starts_with("META-INF/") {
        "meta"
    } else {
        "other"
    }
}

/// Inspects an `.apk` or `.aab` archive on disk.
pub fn inspect_apk(path: &Path) -> IdeResult<ApkAnalysis> {
    if !path.is_file() {
        return Err(IdeError::invalid(format!("Archive does not exist: {}", path.display())));
    }
    let file_size = std::fs::metadata(path)?.len();
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(|e| IdeError::invalid(format!("Invalid APK/AAB archive: {e}")))?;

    let is_aab = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("aab"));
    let mut entries = Vec::with_capacity(archive.len());
    let mut cat_map: BTreeMap<&'static str, (u64, u64, u32)> = BTreeMap::new();
    let mut total_raw_size = 0u64;
    let mut total_compressed_size = 0u64;
    let mut dex_files = Vec::new();
    let mut manifest = ApkManifestSummary::default();

    for i in 0..archive.len() {
        let mut entry =
            archive.by_index(i).map_err(|e| IdeError::invalid(format!("Failed reading archive entry #{i}: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        let name =
            entry.name().map_err(|e| IdeError::invalid(format!("Invalid archive entry name: {e}")))?.into_owned();
        let raw_size = entry.size();
        let compressed_size = entry.compressed_size();
        let category = classify_entry(&name);

        total_raw_size = total_raw_size.saturating_add(raw_size);
        total_compressed_size = total_compressed_size.saturating_add(compressed_size);
        let agg = cat_map.entry(category).or_insert((0, 0, 0));
        agg.0 = agg.0.saturating_add(raw_size);
        agg.1 = agg.1.saturating_add(compressed_size);
        agg.2 = agg.2.saturating_add(1);

        if name.ends_with(".dex") && raw_size <= 64 * 1024 * 1024 {
            let mut buf = Vec::with_capacity(raw_size as usize);
            if entry.read_to_end(&mut buf).is_ok()
                && let Some(dex) = parse_dex(&name, &buf)
            {
                dex_files.push(dex);
            }
        } else if name == "AndroidManifest.xml" && raw_size <= 8 * 1024 * 1024 {
            let mut buf = Vec::with_capacity(raw_size as usize);
            if entry.read_to_end(&mut buf).is_ok() {
                manifest = decode_manifest(&buf);
            }
        }

        entries.push(ApkEntry { path: name, category: category.to_owned(), raw_size, compressed_size });
    }

    entries.sort_by(|a, b| b.raw_size.cmp(&a.raw_size).then_with(|| a.path.cmp(&b.path)));
    let mut categories: Vec<ApkCategorySummary> = cat_map
        .into_iter()
        .map(|(cat, (raw, comp, count))| ApkCategorySummary {
            category: cat.to_owned(),
            raw_size: raw,
            compressed_size: comp,
            file_count: count,
        })
        .collect();
    categories.sort_by_key(|a| std::cmp::Reverse(a.raw_size));
    dex_files.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(ApkAnalysis {
        path: path.to_string_lossy().into_owned(),
        is_aab,
        file_size,
        total_raw_size,
        total_compressed_size,
        entry_count: entries.len() as u32,
        categories,
        entries,
        dex_files,
        manifest,
    })
}

/// Compares two `.apk` / `.aab` archives entry-by-entry by compressed size delta.
pub fn compare_apks(old_path: &Path, new_path: &Path) -> IdeResult<ApkDiff> {
    let old = inspect_apk(old_path)?;
    let new = inspect_apk(new_path)?;
    let old_map: HashMap<&str, u64> = old.entries.iter().map(|e| (e.path.as_str(), e.compressed_size)).collect();
    let new_map: HashMap<&str, u64> = new.entries.iter().map(|e| (e.path.as_str(), e.compressed_size)).collect();

    let mut diff_entries = Vec::new();
    for (path, &new_size) in &new_map {
        match old_map.get(path) {
            None => diff_entries.push(ApkDiffEntry {
                path: (*path).to_owned(),
                old_size: 0,
                new_size,
                delta: new_size as i64,
                status: "added".to_owned(),
            }),
            Some(&old_size) if old_size != new_size => diff_entries.push(ApkDiffEntry {
                path: (*path).to_owned(),
                old_size,
                new_size,
                delta: (new_size as i64) - (old_size as i64),
                status: "modified".to_owned(),
            }),
            _ => {}
        }
    }
    for (path, &old_size) in &old_map {
        if !new_map.contains_key(path) {
            diff_entries.push(ApkDiffEntry {
                path: (*path).to_owned(),
                old_size,
                new_size: 0,
                delta: -(old_size as i64),
                status: "removed".to_owned(),
            });
        }
    }
    diff_entries.sort_by(|a, b| b.delta.abs().cmp(&a.delta.abs()).then_with(|| a.path.cmp(&b.path)));
    diff_entries.truncate(500);

    Ok(ApkDiff {
        old_path: old.path,
        new_path: new.path,
        old_size: old.file_size,
        new_size: new.file_size,
        size_delta: (new.file_size as i64) - (old.file_size as i64),
        entries: diff_entries,
    })
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(off..off + 2)?.try_into().ok()?))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(off..off + 4)?.try_into().ok()?))
}

fn read_uleb128(data: &[u8], off: &mut usize) -> Option<u32> {
    let mut result = 0u32;
    for shift in (0..35).step_by(7) {
        let byte = *data.get(*off)?;
        *off += 1;
        result |= u32::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Some(result);
        }
    }
    None
}

/// Parses a DEX binary file's header, string/type tables, class definitions, and method counts per
/// package.
pub fn parse_dex(name: &str, data: &[u8]) -> Option<ApkDexSummary> {
    if data.len() < 112 || !data.starts_with(b"dex\n") {
        return None;
    }
    let string_count = read_u32_le(data, 56)?;
    let string_off = read_u32_le(data, 60)? as usize;
    let type_count = read_u32_le(data, 64)?;
    let type_off = read_u32_le(data, 68)? as usize;
    let field_count = read_u32_le(data, 80)?;
    let method_count = read_u32_le(data, 88)?;
    let method_off = read_u32_le(data, 92)? as usize;
    let class_count = read_u32_le(data, 96)?;
    let class_off = read_u32_le(data, 100)? as usize;

    let read_string = |idx: u32| -> Option<String> {
        if idx >= string_count {
            return None;
        }
        let mut ptr = read_u32_le(data, string_off + (idx as usize) * 4)? as usize;
        let _utf16_len = read_uleb128(data, &mut ptr)?;
        let end = data.get(ptr..)?.iter().position(|&b| b == 0)?;
        Some(String::from_utf8_lossy(&data[ptr..ptr + end]).into_owned())
    };

    let mut type_packages: Vec<String> = Vec::with_capacity(type_count as usize);
    for t in 0..type_count {
        let desc = read_u32_le(data, type_off + (t as usize) * 4).and_then(read_string).unwrap_or_default();
        type_packages.push(dex_descriptor_package(&desc));
    }

    let mut pkg_counts: HashMap<String, (u32, u32)> = HashMap::new();
    for c in 0..class_count {
        let off = class_off + (c as usize) * 32;
        if let Some(type_idx) = read_u32_le(data, off)
            && let Some(pkg) = type_packages.get(type_idx as usize)
        {
            pkg_counts.entry(pkg.clone()).or_default().0 += 1;
        }
    }
    for m in 0..method_count {
        let off = method_off + (m as usize) * 8;
        if let Some(class_idx) = read_u16_le(data, off)
            && let Some(pkg) = type_packages.get(class_idx as usize)
        {
            pkg_counts.entry(pkg.clone()).or_default().1 += 1;
        }
    }

    let mut packages: Vec<ApkDexPackage> = pkg_counts
        .into_iter()
        .map(|(pkg, (classes, methods))| ApkDexPackage { name: pkg, class_count: classes, method_count: methods })
        .collect();
    packages.sort_by(|a, b| b.method_count.cmp(&a.method_count).then_with(|| a.name.cmp(&b.name)));
    packages.truncate(100);

    Some(ApkDexSummary {
        name: name.to_owned(),
        raw_size: data.len() as u64,
        method_count,
        class_count,
        field_count,
        string_count,
        packages,
    })
}

fn dex_descriptor_package(desc: &str) -> String {
    let inner = desc.trim_start_matches('[');
    if let Some(body) = inner.strip_prefix('L').and_then(|s| s.strip_suffix(';')) {
        match body.rfind('/') {
            Some(slash) => body[..slash].replace('/', "."),
            None => "(default)".to_owned(),
        }
    } else {
        "(primitive)".to_owned()
    }
}

/// Decodes `AndroidManifest.xml` from either Android Binary XML (AXML) or plain UTF-8 XML.
pub fn decode_manifest(data: &[u8]) -> ApkManifestSummary {
    let xml = if data.starts_with(b"<?xml") || data.starts_with(b"<manifest") {
        Some(String::from_utf8_lossy(data).into_owned())
    } else {
        decode_axml(data)
    };
    let mut summary = ApkManifestSummary { xml: xml.clone(), ..Default::default() };
    if let Some(ref text) = xml {
        summary.package_name = extract_xml_attr(text, "manifest", "package");
        summary.version_name = extract_xml_attr(text, "manifest", "versionName");
        summary.version_code = extract_xml_attr(text, "manifest", "versionCode");
        summary.min_sdk = extract_xml_attr(text, "uses-sdk", "minSdkVersion");
        summary.target_sdk = extract_xml_attr(text, "uses-sdk", "targetSdkVersion");
        summary.permissions = extract_permissions(text);
    }
    summary
}

fn extract_xml_attr(xml: &str, tag: &str, attr_name: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let end = xml[start..].find('>')?;
    let header = &xml[start..start + end];
    for needle in [format!("android:{attr_name}=\""), format!("{attr_name}=\"")] {
        if let Some(pos) = header.find(&needle) {
            let val_start = pos + needle.len();
            if let Some(val_end) = header[val_start..].find('"') {
                return Some(header[val_start..val_start + val_end].to_owned());
            }
        }
    }
    None
}

fn extract_permissions(xml: &str) -> Vec<String> {
    let mut perms = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = xml[cursor..].find("<uses-permission") {
        let start = cursor + rel;
        let Some(end) = xml[start..].find('>') else { break };
        let header = &xml[start..start + end];
        for needle in ["android:name=\"", "name=\""] {
            if let Some(pos) = header.find(needle) {
                let val_start = pos + needle.len();
                if let Some(val_end) = header[val_start..].find('"') {
                    let perm = header[val_start..val_start + val_end].to_owned();
                    if !perms.contains(&perm) {
                        perms.push(perm);
                    }
                    break;
                }
            }
        }
        cursor = start + end + 1;
    }
    perms
}

const RES_STRING_POOL_TYPE: u16 = 0x0001;
const RES_XML_TYPE: u16 = 0x0003;
const RES_XML_START_NAMESPACE_TYPE: u16 = 0x0100;
const RES_XML_START_ELEMENT_TYPE: u16 = 0x0102;
const RES_XML_END_ELEMENT_TYPE: u16 = 0x0103;

/// Decodes Android Binary XML (AXML) into readable indented XML text.
pub fn decode_axml(data: &[u8]) -> Option<String> {
    if data.len() < 8 || read_u16_le(data, 0)? != RES_XML_TYPE {
        return None;
    }
    let header_size = read_u16_le(data, 2)? as usize;
    let total_size = (read_u32_le(data, 4)? as usize).min(data.len());
    let mut pos = header_size;
    let mut strings: Vec<String> = Vec::new();
    let mut ns_prefixes: HashMap<String, String> = HashMap::new();
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    let mut depth = 0usize;

    while pos + 8 <= total_size {
        let chunk_type = read_u16_le(data, pos)?;
        let chunk_header_size = read_u16_le(data, pos + 2)? as usize;
        let chunk_size = read_u32_le(data, pos + 4)? as usize;
        if chunk_size < 8 || pos + chunk_size > total_size {
            break;
        }
        match chunk_type {
            RES_STRING_POOL_TYPE => {
                strings = parse_string_pool(&data[pos..pos + chunk_size]).unwrap_or_default();
            }
            RES_XML_START_NAMESPACE_TYPE => {
                let prefix_idx = read_u32_le(data, pos + chunk_header_size)?;
                let uri_idx = read_u32_le(data, pos + chunk_header_size + 4)?;
                if let (Some(prefix), Some(uri)) = (strings.get(prefix_idx as usize), strings.get(uri_idx as usize)) {
                    ns_prefixes.insert(uri.clone(), prefix.clone());
                }
            }
            RES_XML_START_ELEMENT_TYPE => {
                let body = pos + chunk_header_size;
                let name_idx = read_u32_le(data, body + 4)?;
                let attr_size = read_u16_le(data, body + 10)? as usize;
                let attr_count = read_u16_le(data, body + 12)? as usize;
                let tag = strings.get(name_idx as usize).map(String::as_str).unwrap_or("element");
                for _ in 0..depth {
                    out.push_str("  ");
                }
                out.push('<');
                out.push_str(tag);
                if depth == 0 {
                    let mut pairs: Vec<(&String, &String)> = ns_prefixes.iter().collect();
                    pairs.sort_by_key(|(_, p)| *p);
                    for (uri, prefix) in pairs {
                        out.push_str(&format!(" xmlns:{prefix}=\"{uri}\""));
                    }
                }
                let attrs_start = body + 20;
                for a in 0..attr_count {
                    let a_off = attrs_start + a * attr_size.max(20);
                    if a_off + 20 > pos + chunk_size {
                        break;
                    }
                    let ns_idx = read_u32_le(data, a_off)?;
                    let attr_name_idx = read_u32_le(data, a_off + 4)?;
                    let raw_val_idx = read_u32_le(data, a_off + 8)?;
                    let val_type = *data.get(a_off + 15)?;
                    let val_data = read_u32_le(data, a_off + 16)?;
                    let attr_name = strings.get(attr_name_idx as usize).map(String::as_str).unwrap_or("attr");
                    let prefix = if ns_idx != u32::MAX {
                        strings.get(ns_idx as usize).and_then(|uri| ns_prefixes.get(uri)).map(String::as_str)
                    } else {
                        None
                    };
                    let val = format_axml_value(&strings, raw_val_idx, val_type, val_data);
                    out.push(' ');
                    if let Some(p) = prefix {
                        out.push_str(p);
                        out.push(':');
                    }
                    out.push_str(attr_name);
                    out.push_str("=\"");
                    out.push_str(&escape_xml_attr(&val));
                    out.push('"');
                }
                out.push_str(">\n");
                depth += 1;
            }
            RES_XML_END_ELEMENT_TYPE => {
                depth = depth.saturating_sub(1);
                let body = pos + chunk_header_size;
                let name_idx = read_u32_le(data, body + 4)?;
                let tag = strings.get(name_idx as usize).map(String::as_str).unwrap_or("element");
                for _ in 0..depth {
                    out.push_str("  ");
                }
                out.push_str("</");
                out.push_str(tag);
                out.push_str(">\n");
            }
            _ => {}
        }
        pos += chunk_size;
    }
    Some(out)
}

fn parse_string_pool(chunk: &[u8]) -> Option<Vec<String>> {
    let string_count = read_u32_le(chunk, 8)? as usize;
    let flags = read_u32_le(chunk, 16)?;
    let strings_start = read_u32_le(chunk, 20)? as usize;
    let is_utf8 = (flags & (1 << 8)) != 0;
    let offsets_start = 28usize;

    let mut out = Vec::with_capacity(string_count);
    for i in 0..string_count {
        let rel = read_u32_le(chunk, offsets_start + i * 4)? as usize;
        let off = strings_start + rel;
        if off >= chunk.len() {
            out.push(String::new());
            continue;
        }
        if is_utf8 {
            let mut p = off;
            // UTF-16 char len (1-2 bytes) + UTF-8 byte len (1-2 bytes).
            let b0 = *chunk.get(p)?;
            p += if (b0 & 0x80) != 0 { 2 } else { 1 };
            let b1 = *chunk.get(p)?;
            let byte_len = if (b1 & 0x80) != 0 {
                let len = (((b1 & 0x7F) as usize) << 8) | (*chunk.get(p + 1)? as usize);
                p += 2;
                len
            } else {
                p += 1;
                b1 as usize
            };
            let end = (p + byte_len).min(chunk.len());
            out.push(String::from_utf8_lossy(&chunk[p..end]).into_owned());
        } else {
            let mut p = off;
            let first = read_u16_le(chunk, p)? as usize;
            let char_len = if (first & 0x8000) != 0 {
                let second = read_u16_le(chunk, p + 2)? as usize;
                p += 4;
                ((first & 0x7FFF) << 16) | second
            } else {
                p += 2;
                first
            };
            let mut units = Vec::with_capacity(char_len);
            for u in 0..char_len {
                if let Some(code) = read_u16_le(chunk, p + u * 2) {
                    units.push(code);
                }
            }
            out.push(String::from_utf16_lossy(&units));
        }
    }
    Some(out)
}

fn format_axml_value(strings: &[String], raw_idx: u32, val_type: u8, val_data: u32) -> String {
    if raw_idx != u32::MAX
        && let Some(s) = strings.get(raw_idx as usize)
    {
        return s.clone();
    }
    match val_type {
        0x01 => format!("@0x{val_data:08x}"),
        0x03 => strings.get(val_data as usize).cloned().unwrap_or_default(),
        0x10 => (val_data as i32).to_string(),
        0x11 => format!("0x{val_data:x}"),
        0x12 => if val_data != 0 { "true" } else { "false" }.to_owned(),
        0x1c..=0x1f => format!("#{val_data:08x}"),
        _ => format!("0x{val_data:x}"),
    }
}

fn escape_xml_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn build_minimal_dex() -> Vec<u8> {
        // Minimal valid DEX 035 with 2 strings, 1 type ("Lcom/example/Main;"), 1 class, 2 methods.
        let mut buf = vec![0u8; 256];
        buf[0..8].copy_from_slice(b"dex\n035\0");
        let str0_off = 200u32;
        buf[200..220].copy_from_slice(b"\x12Lcom/example/Main;\0");
        let str_ids_off = 112u32;
        buf[112..116].copy_from_slice(&str0_off.to_le_bytes());
        let type_ids_off = 120u32;
        buf[120..124].copy_from_slice(&0u32.to_le_bytes());
        let method_ids_off = 128u32;
        // 2 method_ids pointing to class_idx = 0
        buf[128..130].copy_from_slice(&0u16.to_le_bytes());
        buf[136..138].copy_from_slice(&0u16.to_le_bytes());
        let class_defs_off = 160u32;
        buf[160..164].copy_from_slice(&0u32.to_le_bytes());

        buf[56..60].copy_from_slice(&1u32.to_le_bytes()); // string_ids_size
        buf[60..64].copy_from_slice(&str_ids_off.to_le_bytes());
        buf[64..68].copy_from_slice(&1u32.to_le_bytes()); // type_ids_size
        buf[68..72].copy_from_slice(&type_ids_off.to_le_bytes());
        buf[88..92].copy_from_slice(&2u32.to_le_bytes()); // method_ids_size
        buf[92..96].copy_from_slice(&method_ids_off.to_le_bytes());
        buf[96..100].copy_from_slice(&1u32.to_le_bytes()); // class_defs_size
        buf[100..104].copy_from_slice(&class_defs_off.to_le_bytes());
        buf
    }

    #[test]
    fn inspects_and_diffs_synthetic_apks() {
        let dir = tempfile::tempdir().unwrap();
        let apk1 = dir.path().join("v1.apk");
        let apk2 = dir.path().join("v2.apk");
        let dex = build_minimal_dex();
        let manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest package="com.example.demo" android:versionName="1.0" android:versionCode="1">
  <uses-sdk android:minSdkVersion="24" android:targetSdkVersion="36"/>
  <uses-permission android:name="android.permission.INTERNET"/>
</manifest>"#;

        {
            let mut z = zip::ZipWriter::new(File::create(&apk1).unwrap());
            let opts = SimpleFileOptions::default();
            z.start_file("AndroidManifest.xml", opts).unwrap();
            z.write_all(manifest.as_bytes()).unwrap();
            z.start_file("classes.dex", opts).unwrap();
            z.write_all(&dex).unwrap();
            z.start_file("lib/arm64-v8a/libnative.so", opts).unwrap();
            z.write_all(&vec![0xAA; 1024]).unwrap();
            z.finish().unwrap();
        }
        {
            let mut z = zip::ZipWriter::new(File::create(&apk2).unwrap());
            let opts = SimpleFileOptions::default();
            z.start_file("AndroidManifest.xml", opts).unwrap();
            z.write_all(manifest.as_bytes()).unwrap();
            z.start_file("classes.dex", opts).unwrap();
            z.write_all(&dex).unwrap();
            z.start_file("assets/model.bin", opts).unwrap();
            z.write_all(&vec![0xBB; 4096]).unwrap();
            z.finish().unwrap();
        }

        let info = inspect_apk(&apk1).unwrap();
        assert!(!info.is_aab);
        assert_eq!(info.entry_count, 3);
        assert_eq!(info.dex_files.len(), 1);
        assert_eq!(info.dex_files[0].method_count, 2);
        assert_eq!(info.dex_files[0].class_count, 1);
        assert_eq!(info.dex_files[0].packages[0].name, "com.example");
        assert_eq!(info.manifest.package_name.as_deref(), Some("com.example.demo"));
        assert_eq!(info.manifest.min_sdk.as_deref(), Some("24"));
        assert_eq!(info.manifest.permissions, vec!["android.permission.INTERNET"]);

        let diff = compare_apks(&apk1, &apk2).unwrap();
        assert!(diff.entries.iter().any(|e| e.path == "assets/model.bin" && e.status == "added"));
        assert!(diff.entries.iter().any(|e| e.path == "lib/arm64-v8a/libnative.so" && e.status == "removed"));
    }
}
