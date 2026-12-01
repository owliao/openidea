//! Android Lint report parser (`build/reports/lint-results-<variant>.xml`).
//!
//! Parses AGP's standard XML lint output into structured issues with 0-based line/column
//! coordinates so OpenIDEA can display them inline in editors and in the Problems tool window.

use ide_core::ipc_path::IpcPath;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};

/// A single issue reported by Android Lint (`lint-results-<variant>.xml`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidLintIssue {
    pub id: String,
    /// Normalized severity: `"error"`, `"warning"`, or `"info"`.
    pub severity: String,
    pub message: String,
    pub category: String,
    pub explanation: Option<String>,
    pub path: IpcPath,
    /// 0-based line number.
    pub line: u32,
    /// 0-based column number.
    pub col: u32,
}

/// Locates `<module>/build/reports/lint-results-<variant>.xml` (falling back to `lint-results.xml`).
pub fn find_lint_report(module_dir: &Path, variant: &str) -> Option<PathBuf> {
    let reports = module_dir.join("build/reports");
    let variant = if variant.trim().is_empty() { "debug" } else { variant.trim() };
    let candidates = [
        reports.join(format!("lint-results-{variant}.xml")),
        reports.join(format!("lint-results-{}.xml", variant.to_ascii_lowercase())),
        reports.join("lint-results.xml"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// Parses an existing Android Lint XML report for `module_dir` / `variant`, returning an empty list
/// if no report exists yet.
pub fn read_lint_report(module_dir: &Path, variant: &str) -> Vec<AndroidLintIssue> {
    let Some(report) = find_lint_report(module_dir, variant) else { return Vec::new() };
    let Ok(xml) = std::fs::read_to_string(&report) else { return Vec::new() };
    parse_lint_xml(&xml, module_dir)
}

/// Builds the Gradle Lint task name (e.g. `:app:lintDebug`).
pub fn lint_task_for(module_path: &str, variant: &str) -> String {
    let variant = if variant.trim().is_empty() { "debug" } else { variant.trim() };
    let mut chars = variant.chars();
    let cap = match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => "Debug".to_owned(),
    };
    let module = module_path.trim();
    if module.is_empty() || module == ":" {
        format!("lint{cap}")
    } else if module.starts_with(':') {
        format!("{module}:lint{cap}")
    } else {
        format!(":{module}:lint{cap}")
    }
}

/// Parses AGP's `<issues><issue ...><location .../></issue></issues>` XML into [`AndroidLintIssue`].
pub fn parse_lint_xml(xml: &str, module_dir: &Path) -> Vec<AndroidLintIssue> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = xml[cursor..].find("<issue") {
        let start = cursor + rel;
        if !xml.as_bytes().get(start + 6).is_some_and(u8::is_ascii_whitespace) {
            cursor = start + 6;
            continue;
        }
        let Some(open_end_rel) = xml[start..].find('>') else { break };
        let open_end = start + open_end_rel;
        let open_tag = &xml[start + 6..open_end];
        let self_closing = open_tag.trim_end().ends_with('/');
        let block_end = if self_closing {
            open_end + 1
        } else {
            match xml[open_end + 1..].find("</issue>") {
                Some(end_rel) => open_end + 1 + end_rel + "</issue>".len(),
                None => xml.len(),
            }
        };
        let body = if self_closing { "" } else { &xml[open_end + 1..block_end.saturating_sub("</issue>".len())] };

        let id = attr(open_tag, "id").unwrap_or_default();
        let severity = normalize_severity(attr(open_tag, "severity").as_deref().unwrap_or("warning"));
        let message = attr(open_tag, "message").unwrap_or_default();
        let category = attr(open_tag, "category").unwrap_or_default();
        let explanation = attr(open_tag, "explanation").filter(|s| !s.is_empty());

        let mut loc_cursor = 0;
        while let Some(loc_rel) = body[loc_cursor..].find("<location") {
            let loc_start = loc_cursor + loc_rel;
            let Some(loc_end_rel) = body[loc_start..].find('>') else { break };
            let loc_tag = &body[loc_start + 9..loc_start + loc_end_rel];
            if let Some(file_raw) = attr(loc_tag, "file").filter(|s| !s.is_empty()) {
                let p = PathBuf::from(&file_raw);
                let resolved = if p.is_absolute() { p } else { module_dir.join(p) };
                // AGP reports 1-based line and column numbers.
                let line = attr(loc_tag, "line").and_then(|v| v.parse::<u32>().ok()).unwrap_or(1).saturating_sub(1);
                let col = attr(loc_tag, "column").and_then(|v| v.parse::<u32>().ok()).unwrap_or(1).saturating_sub(1);
                out.push(AndroidLintIssue {
                    id: id.clone(),
                    severity: severity.to_owned(),
                    message: message.clone(),
                    category: category.clone(),
                    explanation: explanation.clone(),
                    path: IpcPath(resolved),
                    line,
                    col,
                });
            }
            loc_cursor = loc_start + loc_end_rel + 1;
        }
        cursor = block_end;
    }
    out
}

fn normalize_severity(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fatal" | "error" => "error",
        "warning" => "warning",
        _ => "info",
    }
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let needle = format!("{name}=");
    let mut from = 0;
    while let Some(rel) = tag[from..].find(&needle) {
        let pos = from + rel;
        let ok = pos == 0 || bytes[pos - 1].is_ascii_whitespace();
        if ok {
            let after_eq = pos + needle.len();
            let quote = *bytes.get(after_eq)?;
            if quote == b'"' || quote == b'\'' {
                let val_start = after_eq + 1;
                let end_rel = tag[val_start..].find(quote as char)?;
                return Some(unescape_xml(&tag[val_start..val_start + end_rel]));
            }
        }
        from = pos + 1;
    }
    None
}

fn unescape_xml(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#10;", "\n")
        .replace("&#13;", "\r")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agp_lint_xml_with_zero_based_positions() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<issues format="6" by="lint 9.5.3">
    <issue
        id="HardcodedText"
        severity="Warning"
        message="Hardcoded string &quot;Hello&quot;, should use `@string` resource"
        category="Internationalization"
        explanation="Hardcoding text attributes directly in layout files is bad for several reasons.">
        <location
            file="src/main/res/layout/activity_main.xml"
            line="12"
            column="9"/>
    </issue>
    <issue
        id="MissingPermission"
        severity="Fatal"
        message="Missing ACCESS_FINE_LOCATION permission"
        category="Correctness">
        <location
            file="/abs/app/src/main/java/MainActivity.java"
            line="40"
            column="5"/>
    </issue>
</issues>"#;
        let mod_dir = Path::new("/project/app");
        let issues = parse_lint_xml(xml, mod_dir);
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].id, "HardcodedText");
        assert_eq!(issues[0].severity, "warning");
        assert_eq!(issues[0].message, "Hardcoded string \"Hello\", should use `@string` resource");
        assert_eq!(issues[0].path.0, PathBuf::from("/project/app/src/main/res/layout/activity_main.xml"));
        assert_eq!(issues[0].line, 11);
        assert_eq!(issues[0].col, 8);
        assert_eq!(issues[1].severity, "error");
        assert_eq!(issues[1].line, 39);
        assert_eq!(issues[1].col, 4);
        assert_eq!(lint_task_for(":app", "debug"), ":app:lintDebug");
    }
}
