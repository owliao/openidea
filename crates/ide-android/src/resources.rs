//! Pure-Rust Android `res/` resource indexer for `R.<type>.<name>` and `@<type>/<name>`
//! bidirectional navigation and inline value/color previews.
//!
//! Reads only files on disk (never executes external tools or Gradle), so it is safe in
//! restricted mode (`trust = always`). Coordinates are 0-based lines and 0-based UTF-16 columns.

use ide_core::ipc_path::IpcPath;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};

/// A single Android resource declaration located inside a project's `res/` directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidResourceEntry {
    /// Resource type (`string`, `color`, `dimen`, `style`, `id`, `layout`, `drawable`, `mipmap`, …).
    pub res_type: String,
    /// Resource identifier (`app_name`, `activity_main`, `btn_submit`, …).
    pub name: String,
    /// Inline value when declared in `res/values*/*.xml` (trimmed, capped for preview).
    pub value: Option<String>,
    /// Configuration qualifier (e.g. `""`, `"night"`, `"zh-rCN"`, `"hdpi"`).
    pub qualifier: String,
    pub path: IpcPath,
    /// 0-based line number.
    pub line: u32,
    /// 0-based UTF-16 column offset.
    pub col: u32,
}

const SKIP_DIRS: &[&str] = &[".git", ".gradle", ".idea", ".openidea", "build", "node_modules", "target"];

const FILE_RES_TYPES: &[&str] = &[
    "anim",
    "animator",
    "color",
    "drawable",
    "font",
    "interpolator",
    "layout",
    "menu",
    "mipmap",
    "navigation",
    "raw",
    "transition",
    "xml",
];

const ID_SCAN_TYPES: &[&str] = &["layout", "menu", "navigation"];

/// Finds all `res/` directories within `project_root` (up to 4 levels deep, matching standard
/// Gradle layouts such as `app/src/main/res` and `libs/core/src/debug/res`).
pub fn find_res_dirs(project_root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    collect_res_dirs(project_root, 0, &mut dirs);
    dirs.sort();
    dirs
}

fn collect_res_dirs(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if SKIP_DIRS.contains(&name.as_ref()) {
            continue;
        }
        if name == "res" && looks_like_android_res_dir(&path) {
            out.push(path);
            continue;
        }
        collect_res_dirs(&path, depth + 1, out);
    }
}

fn looks_like_android_res_dir(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let base = name.split('-').next().unwrap_or("");
        if base == "values" || FILE_RES_TYPES.contains(&base) {
            return true;
        }
    }
    false
}

/// Converts a byte offset in `text` into `(0-based line, 0-based UTF-16 column)`.
fn byte_to_line_col_utf16(text: &str, byte_offset: usize) -> (u32, u32) {
    let clamped = byte_offset.min(text.len());
    let prefix = &text[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
    let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
    let col = text[line_start..clamped].encode_utf16().count() as u32;
    (line, col)
}

/// Scans all Android `res/` directories in `project_root`.
pub fn index_project_resources(project_root: &Path) -> Vec<AndroidResourceEntry> {
    let mut out = Vec::new();
    for res_dir in find_res_dirs(project_root) {
        index_res_dir(&res_dir, &mut out);
    }
    sort_resources(&mut out);
    out
}

/// Resolves all declarations matching `(res_type, name)` across `project_root`, with default
/// (unqualified) resources ordered first.
pub fn resolve_project_resource(project_root: &Path, res_type: &str, name: &str) -> Vec<AndroidResourceEntry> {
    let want_type = res_type.trim();
    let want_name = name.trim();
    if want_type.is_empty() || want_name.is_empty() {
        return Vec::new();
    }
    let mut matches: Vec<AndroidResourceEntry> = index_project_resources(project_root)
        .into_iter()
        .filter(|entry| entry.res_type == want_type && entry.name == want_name)
        .collect();
    sort_resources(&mut matches);
    matches
}

fn sort_resources(entries: &mut [AndroidResourceEntry]) {
    entries.sort_by(|a, b| {
        a.res_type
            .cmp(&b.res_type)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.qualifier.is_empty().cmp(&b.qualifier.is_empty()).reverse())
            .then_with(|| a.qualifier.cmp(&b.qualifier))
            .then_with(|| a.path.0.cmp(&b.path.0))
            .then_with(|| a.line.cmp(&b.line))
    });
}

fn index_res_dir(res_dir: &Path, out: &mut Vec<AndroidResourceEntry>) {
    let Ok(buckets) = std::fs::read_dir(res_dir) else { return };
    for bucket in buckets.flatten() {
        let bucket_path = bucket.path();
        if !bucket_path.is_dir() {
            continue;
        }
        let dir_name = bucket.file_name().to_string_lossy().into_owned();
        let (base_type, qualifier) = match dir_name.split_once('-') {
            Some((b, q)) => (b, q.to_owned()),
            None => (dir_name.as_str(), String::new()),
        };
        let Ok(files) = std::fs::read_dir(&bucket_path) else { continue };
        for file_entry in files.flatten() {
            let file_path = file_entry.path();
            if !file_path.is_file() {
                continue;
            }
            let file_name = file_entry.file_name().to_string_lossy().into_owned();
            if file_name.starts_with('.') {
                continue;
            }
            if base_type == "values" {
                if file_name.ends_with(".xml")
                    && let Ok(text) = std::fs::read_to_string(&file_path)
                {
                    parse_values_xml(&text, &file_path, &qualifier, out);
                }
                continue;
            }
            if FILE_RES_TYPES.contains(&base_type) {
                let stem = resource_file_stem(&file_name);
                if !stem.is_empty() {
                    out.push(AndroidResourceEntry {
                        res_type: base_type.to_owned(),
                        name: stem.to_owned(),
                        value: None,
                        qualifier: qualifier.clone(),
                        path: IpcPath(file_path.clone()),
                        line: 0,
                        col: 0,
                    });
                }
                if ID_SCAN_TYPES.contains(&base_type)
                    && file_name.ends_with(".xml")
                    && let Ok(text) = std::fs::read_to_string(&file_path)
                {
                    parse_xml_ids(&text, &file_path, &qualifier, out);
                }
            }
        }
    }
}

fn resource_file_stem(file_name: &str) -> &str {
    if let Some(stem) = file_name.strip_suffix(".9.png") {
        return stem;
    }
    match file_name.rsplit_once('.') {
        Some((stem, _)) => stem,
        None => file_name,
    }
}

fn parse_values_xml(text: &str, file_path: &Path, qualifier: &str, out: &mut Vec<AndroidResourceEntry>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(lt_rel) = text[i..].find('<') else { break };
        let start = i + lt_rel;
        if text[start..].starts_with("<!--") {
            match text[start + 4..].find("-->") {
                Some(end_rel) => {
                    i = start + 4 + end_rel + 3;
                    continue;
                }
                None => break,
            }
        }
        let Some(gt_rel) = text[start..].find('>') else { break };
        let tag_end = start + gt_rel;
        let open_tag = &text[start + 1..tag_end];
        let trimmed = open_tag.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('?') || trimmed.starts_with('!') {
            i = tag_end + 1;
            continue;
        }
        let tag_name = trimmed.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        let self_closing = trimmed.ends_with('/');

        let mapped_type = match tag_name {
            "string" => Some("string"),
            "color" => Some("color"),
            "dimen" => Some("dimen"),
            "style" => Some("style"),
            "bool" => Some("bool"),
            "integer" => Some("integer"),
            "plurals" => Some("plurals"),
            "attr" => Some("attr"),
            "array" | "string-array" | "integer-array" => Some("array"),
            "item" => extract_attr_value(open_tag, "type").map(|(val, _)| val),
            _ => None,
        };

        if let Some(res_type) = mapped_type
            && let Some((name, name_rel)) = extract_attr_value(open_tag, "name")
            && !name.is_empty()
        {
            let name_offset = start + 1 + name_rel;
            let (line, col) = byte_to_line_col_utf16(text, name_offset);
            let value =
                if !self_closing && matches!(tag_name, "string" | "color" | "dimen" | "bool" | "integer" | "item") {
                    let close = format!("</{tag_name}>");
                    text[tag_end + 1..].find(&close).and_then(|end_rel| {
                        let raw = text[tag_end + 1..tag_end + 1 + end_rel].trim();
                        if raw.is_empty() || raw.contains('<') {
                            None
                        } else {
                            let clipped: String = raw.chars().take(200).collect();
                            Some(clipped)
                        }
                    })
                } else {
                    None
                };
            out.push(AndroidResourceEntry {
                res_type: res_type.to_owned(),
                name: name.to_owned(),
                value,
                qualifier: qualifier.to_owned(),
                path: IpcPath(file_path.to_path_buf()),
                line,
                col,
            });
        }

        i = tag_end + 1;
    }
}

/// Extracts an XML attribute value and its byte offset relative to `tag`.
fn extract_attr_value<'a>(tag: &'a str, attr: &str) -> Option<(&'a str, usize)> {
    let bytes = tag.as_bytes();
    let needle = format!("{attr}=");
    let mut search_from = 0;
    while let Some(rel) = tag[search_from..].find(&needle) {
        let pos = search_from + rel;
        let boundary_ok = pos == 0 || bytes[pos - 1].is_ascii_whitespace() || bytes[pos - 1] == b':';
        if boundary_ok {
            let after_eq = pos + needle.len();
            let quote = *bytes.get(after_eq)?;
            if quote == b'"' || quote == b'\'' {
                let val_start = after_eq + 1;
                let end_rel = tag[val_start..].find(quote as char)?;
                return Some((&tag[val_start..val_start + end_rel], val_start));
            }
        }
        search_from = pos + 1;
    }
    None
}

fn parse_xml_ids(text: &str, file_path: &Path, qualifier: &str, out: &mut Vec<AndroidResourceEntry>) {
    let mut i = 0;
    let needle = "@+id/";
    while let Some(rel) = text[i..].find(needle) {
        let id_start = i + rel + needle.len();
        let name: String =
            text[id_start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.').collect();
        if !name.is_empty() {
            let (line, col) = byte_to_line_col_utf16(text, id_start);
            out.push(AndroidResourceEntry {
                res_type: "id".to_owned(),
                name,
                value: None,
                qualifier: qualifier.to_owned(),
                path: IpcPath(file_path.to_path_buf()),
                line,
                col,
            });
        }
        i = id_start;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_values_files_and_layout_ids_with_utf16_positions() {
        let dir = tempfile::tempdir().unwrap();
        let res = dir.path().join("app/src/main/res");
        std::fs::create_dir_all(res.join("values")).unwrap();
        std::fs::create_dir_all(res.join("values-zh")).unwrap();
        std::fs::create_dir_all(res.join("layout")).unwrap();
        std::fs::create_dir_all(res.join("drawable-hdpi")).unwrap();

        std::fs::write(
            res.join("values/strings.xml"),
            "<resources>\n    <string name=\"app_name\">Hello 世界</string>\n    <color name=\"brand\">#FF6200EE</color>\n    <item type=\"id\" name=\"manual_id\" />\n</resources>\n",
        )
        .unwrap();
        std::fs::write(
            res.join("values-zh/strings.xml"),
            "<resources>\n    <string name=\"app_name\">你好世界</string>\n</resources>\n",
        )
        .unwrap();
        std::fs::write(
            res.join("layout/activity_main.xml"),
            "<LinearLayout>\n    <TextView android:id=\"@+id/greeting_text\" />\n</LinearLayout>\n",
        )
        .unwrap();
        std::fs::write(res.join("drawable-hdpi/ic_logo.9.png"), b"").unwrap();

        let app_names = resolve_project_resource(dir.path(), "string", "app_name");
        assert_eq!(app_names.len(), 2);
        assert_eq!(app_names[0].qualifier, "");
        assert_eq!(app_names[0].value.as_deref(), Some("Hello 世界"));
        assert_eq!(app_names[0].line, 1);
        assert_eq!(app_names[1].qualifier, "zh");
        assert_eq!(app_names[1].value.as_deref(), Some("你好世界"));

        let brand = resolve_project_resource(dir.path(), "color", "brand");
        assert_eq!(brand.len(), 1);
        assert_eq!(brand[0].value.as_deref(), Some("#FF6200EE"));

        let layout = resolve_project_resource(dir.path(), "layout", "activity_main");
        assert_eq!(layout.len(), 1);
        assert_eq!(layout[0].line, 0);

        let greeting_id = resolve_project_resource(dir.path(), "id", "greeting_text");
        assert_eq!(greeting_id.len(), 1);
        assert_eq!(greeting_id[0].line, 1);

        let manual_id = resolve_project_resource(dir.path(), "id", "manual_id");
        assert_eq!(manual_id.len(), 1);

        let logo = resolve_project_resource(dir.path(), "drawable", "ic_logo");
        assert_eq!(logo.len(), 1);
        assert_eq!(logo[0].qualifier, "hdpi");
    }

    #[test]
    fn finds_agp_merged_manifest_blame_and_generated_sources() {
        let dir = tempfile::tempdir().unwrap();
        let mod_dir = dir.path().join("app");
        assert!(!has_generated_android_sources(&mod_dir));
        assert!(find_merged_manifest(&mod_dir, "debug").is_none());

        let merged = mod_dir.join("build/intermediates/merged_manifest/debug/processDebugMainManifest");
        let logs = mod_dir.join("build/outputs/logs");
        std::fs::create_dir_all(&merged).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(mod_dir.join("build/generated/source/buildConfig/debug")).unwrap();
        std::fs::write(merged.join("AndroidManifest.xml"), "<manifest/>").unwrap();
        std::fs::write(logs.join("manifest-merger-debug-report.txt"), "MERGED").unwrap();

        assert!(has_generated_android_sources(&mod_dir));
        let found = find_merged_manifest(&mod_dir, "debug").unwrap();
        assert_eq!(found.manifest_path.0, merged.join("AndroidManifest.xml"));
        assert_eq!(found.blame_path.unwrap().0, logs.join("manifest-merger-debug-report.txt"));
        assert_eq!(generate_sources_task_for(":app", "debug"), ":app:compileDebugSources");
    }
}

/// Locations of an AGP merged `AndroidManifest.xml` and optional merger blame report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidMergedManifest {
    pub manifest_path: IpcPath,
    pub blame_path: Option<IpcPath>,
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Returns the Gradle task name that generates Android sources (`R`, BuildConfig, ViewBinding, KSP/KAPT).
pub fn generate_sources_task_for(module: &str, variant: &str) -> String {
    let cap = capitalize_first(variant);
    let prefix = module.trim_end_matches(':');
    if prefix.is_empty() { format!(":compile{cap}Sources") } else { format!("{prefix}:compile{cap}Sources") }
}

/// Checks whether AGP has generated sources (`R`, BuildConfig, ViewBinding, etc.) for `module_dir`.
pub fn has_generated_android_sources(module_dir: &Path) -> bool {
    let build = module_dir.join("build");
    if !build.is_dir() {
        return false;
    }
    build.join("generated").is_dir()
        || build.join("intermediates/compile_and_runtime_not_namespaced_r_class_jar").is_dir()
        || build.join("intermediates/runtime_symbol_list").is_dir()
}

/// Locates the AGP merged `AndroidManifest.xml` and merger blame report for `module_dir` and `variant`.
pub fn find_merged_manifest(module_dir: &Path, variant: &str) -> Option<AndroidMergedManifest> {
    let cap = capitalize_first(variant);
    let candidates = [
        module_dir.join(format!(
            "build/intermediates/merged_manifest/{variant}/process{cap}MainManifest/AndroidManifest.xml"
        )),
        module_dir.join(format!(
            "build/intermediates/merged_manifests/{variant}/process{cap}MainManifest/AndroidManifest.xml"
        )),
        module_dir.join(format!("build/intermediates/merged_manifests/{variant}/AndroidManifest.xml")),
        module_dir.join(format!(
            "build/intermediates/packaged_manifests/{variant}/process{cap}ManifestForPackage/AndroidManifest.xml"
        )),
        module_dir.join(format!("build/intermediates/packaged_manifests/{variant}/AndroidManifest.xml")),
    ];
    let manifest_path = candidates.into_iter().find(|p| p.is_file())?;
    let blame_candidate = module_dir.join(format!("build/outputs/logs/manifest-merger-{variant}-report.txt"));
    let blame_path = blame_candidate.is_file().then_some(IpcPath(blame_candidate));
    Some(AndroidMergedManifest { manifest_path: IpcPath(manifest_path), blame_path })
}
