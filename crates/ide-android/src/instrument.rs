//! Android Instrumented Test runner (`adb shell am instrument -w -r`) and pure-Rust JUnit XML /
//! `INSTRUMENTATION_STATUS` result parsers, shared by the IDE runner and MCP `android_run_tests`.

use crate::{adb_executable, adb_in_sdk, process};
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const INSTRUMENT_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AndroidTestStatus {
    Passed,
    Failed,
    Skipped,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidTestCaseResult {
    pub class_name: String,
    pub test_name: String,
    pub status: AndroidTestStatus,
    pub stack: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AndroidInstrumentReport {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total: usize,
    pub short_msg: Option<String>,
    pub tests: Vec<AndroidTestCaseResult>,
}

fn resolve_adb(sdk_root: Option<&Path>) -> IdeResult<PathBuf> {
    sdk_root
        .and_then(adb_in_sdk)
        .or_else(adb_executable)
        .ok_or_else(|| IdeError::unavailable("adb was not found: install Android SDK platform-tools"))
}

/// Parses `adb shell am instrument -w -r` stdout into structured test case outcomes.
pub fn parse_instrumentation_output(stdout: &str) -> AndroidInstrumentReport {
    let mut report = AndroidInstrumentReport::default();
    let mut current: HashMap<String, String> = HashMap::new();
    let mut last_key: Option<String> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("INSTRUMENTATION_STATUS: ") {
            if let Some((k, v)) = rest.split_once('=') {
                let key = k.trim().to_owned();
                current.insert(key.clone(), v.to_owned());
                last_key = Some(key);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("INSTRUMENTATION_STATUS_CODE: ") {
            let code = rest.trim().parse::<i32>().unwrap_or(0);
            last_key = None;
            // Code 1 = START of a test case; only finalize on completion codes (0, -1, -2, -3, -4).
            if code != 1
                && let (Some(class_name), Some(test_name)) = (current.get("class"), current.get("test"))
            {
                let status = match code {
                    0 => {
                        report.passed += 1;
                        AndroidTestStatus::Passed
                    }
                    -3 | -4 => {
                        report.skipped += 1;
                        AndroidTestStatus::Skipped
                    }
                    -2 => {
                        report.failed += 1;
                        AndroidTestStatus::Failed
                    }
                    _ => {
                        report.failed += 1;
                        AndroidTestStatus::Error
                    }
                };
                let stack = current.get("stack").map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
                report.tests.push(AndroidTestCaseResult {
                    class_name: class_name.clone(),
                    test_name: test_name.clone(),
                    status,
                    stack,
                });
            }
            current.clear();
            continue;
        }
        if let Some(rest) = line.strip_prefix("INSTRUMENTATION_RESULT: ") {
            last_key = None;
            if let Some((k, v)) = rest.split_once('=')
                && k.trim() == "shortMsg"
            {
                report.short_msg = Some(v.trim().to_owned());
            }
            continue;
        }
        if line.starts_with("INSTRUMENTATION_CODE:") || line.starts_with("INSTRUMENTATION_FAILED:") {
            last_key = None;
            continue;
        }
        // Multi-line continuation (primarily `stack=` stacktraces).
        if let Some(ref key) = last_key
            && let Some(val) = current.get_mut(key)
        {
            val.push('\n');
            val.push_str(line);
        }
    }

    report.total = report.tests.len();
    report
}

/// Detects the instrumentation runner component `<application_id>.test/<runner>` from Gradle files.
pub fn detect_instrumentation_runner(module_dir: &Path, application_id: &str) -> String {
    let mut runner = "androidx.test.runner.AndroidJUnitRunner".to_owned();
    for file in ["build.gradle.kts", "build.gradle"] {
        if let Ok(text) = std::fs::read_to_string(module_dir.join(file)) {
            for line in text.lines() {
                if !line.contains("testInstrumentationRunner") {
                    continue;
                }
                if let Some(found) = extract_quoted_string(line)
                    && !found.is_empty()
                {
                    runner = found;
                    break;
                }
            }
        }
    }
    let test_pkg =
        if application_id.ends_with(".test") { application_id.to_owned() } else { format!("{application_id}.test") };
    format!("{test_pkg}/{runner}")
}

fn extract_quoted_string(line: &str) -> Option<String> {
    for quote in ['"', '\''] {
        if let Some(start) = line.find(quote) {
            let rest = &line[start + 1..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_owned());
            }
        }
    }
    None
}

/// Runs `adb -s <serial> shell am instrument -w -r` directly on a connected device.
pub fn adb_run_instrument(
    serial: &str,
    runner_component: &str,
    class_filter: Option<&str>,
    sdk_root: Option<&Path>,
) -> IdeResult<AndroidInstrumentReport> {
    let runner = runner_component.trim();
    if runner.is_empty() || !runner.contains('/') || runner.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(IdeError::invalid("Invalid instrumentation runner component (expected <pkg>/<runner>)"));
    }
    let adb = resolve_adb(sdk_root)?;
    let mut cmd = Command::new(adb);
    cmd.args(["-s", serial, "shell", "am", "instrument", "-w", "-r"]);
    if let Some(filter) = class_filter.map(str::trim).filter(|s| !s.is_empty()) {
        if filter.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(IdeError::invalid("Invalid instrumentation class filter"));
        }
        cmd.args(["-e", "class", filter]);
    }
    cmd.arg(runner);
    let out = process::run(cmd, INSTRUMENT_TIMEOUT, None)?;
    let report = parse_instrumentation_output(&out.stdout);
    if !out.success && report.tests.is_empty() && report.short_msg.is_none() {
        let msg = if !out.stderr.trim().is_empty() { out.stderr.trim() } else { out.stdout.trim() };
        return Err(IdeError::unavailable(if msg.is_empty() {
            "am instrument failed".to_owned()
        } else {
            msg.to_owned()
        }));
    }
    Ok(report)
}

/// Parses Gradle JUnit XML test result files (`TEST-*.xml`) recursively inside `dir`.
pub fn parse_junit_xml_dir(dir: &Path) -> AndroidInstrumentReport {
    let mut report = AndroidInstrumentReport::default();
    collect_junit_xml(dir, 0, &mut report);
    report.total = report.tests.len();
    report
}

fn collect_junit_xml(dir: &Path, depth: usize, report: &mut AndroidInstrumentReport) {
    if depth > 4 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_junit_xml(&p, depth + 1, report);
        } else if p.is_file()
            && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("TEST-") && n.ends_with(".xml"))
            && let Ok(xml) = std::fs::read_to_string(&p)
        {
            parse_junit_xml_text(&xml, report);
        }
    }
}

fn parse_junit_xml_text(xml: &str, report: &mut AndroidInstrumentReport) {
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find("<testcase") {
        let start = pos + rel;
        let after_tag = &xml[start + "<testcase".len()..];
        if !after_tag.starts_with(|c: char| c.is_ascii_whitespace()) {
            pos = start + "<testcase".len();
            continue;
        }
        let Some(gt_rel) = xml[start..].find('>') else { break };
        let open_end = start + gt_rel;
        let open_tag = &xml[start..=open_end];
        let self_closing = open_tag.ends_with("/>");

        let class_name = xml_attr(open_tag, "classname").unwrap_or_default();
        let test_name = xml_attr(open_tag, "name").unwrap_or_default();

        let (body, next_pos) = if self_closing {
            ("", open_end + 1)
        } else if let Some(close_rel) = xml[open_end + 1..].find("</testcase>") {
            let body = &xml[open_end + 1..open_end + 1 + close_rel];
            (body, open_end + 1 + close_rel + "</testcase>".len())
        } else {
            ("", open_end + 1)
        };

        let (status, stack) = if body.contains("<skipped") {
            report.skipped += 1;
            (AndroidTestStatus::Skipped, None)
        } else if let Some(fail_msg) = extract_tag_text(body, "failure").or_else(|| extract_tag_text(body, "error")) {
            report.failed += 1;
            (AndroidTestStatus::Failed, Some(fail_msg))
        } else {
            report.passed += 1;
            (AndroidTestStatus::Passed, None)
        };

        report.tests.push(AndroidTestCaseResult { class_name, test_name, status, stack });
        pos = next_pos;
    }
}

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')?;
    Some(xml_unescape(&tag[start..start + end]))
}

fn extract_tag_text(body: &str, tag_name: &str) -> Option<String> {
    let open = format!("<{tag_name}");
    let start = body.find(&open)?;
    let gt = body[start..].find('>')? + start;
    let open_tag = &body[start..=gt];
    let attr_msg = xml_attr(open_tag, "message");
    if open_tag.ends_with("/>") {
        return attr_msg.or_else(|| Some(format!("{tag_name} (no message)")));
    }
    let close = format!("</{tag_name}>");
    let inner = body[gt + 1..].find(&close).map(|end| body[gt + 1..gt + 1 + end].trim()).unwrap_or("");
    let text = xml_unescape(inner);
    if !text.is_empty() { Some(text) } else { attr_msg.or_else(|| Some(format!("{tag_name} (no message)"))) }
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_am_instrument_raw_protocol() {
        let output = "\
INSTRUMENTATION_STATUS: class=com.example.LoginTest
INSTRUMENTATION_STATUS: current=1
INSTRUMENTATION_STATUS: test=logsIn
INSTRUMENTATION_STATUS_CODE: 1
INSTRUMENTATION_STATUS: class=com.example.LoginTest
INSTRUMENTATION_STATUS: current=1
INSTRUMENTATION_STATUS: test=logsIn
INSTRUMENTATION_STATUS_CODE: 0
INSTRUMENTATION_STATUS: class=com.example.LoginTest
INSTRUMENTATION_STATUS: current=2
INSTRUMENTATION_STATUS: test=rejectsEmpty
INSTRUMENTATION_STATUS_CODE: 1
INSTRUMENTATION_STATUS: class=com.example.LoginTest
INSTRUMENTATION_STATUS: stack=java.lang.AssertionError: expected true
\tat com.example.LoginTest.rejectsEmpty(LoginTest.kt:24)
INSTRUMENTATION_STATUS: test=rejectsEmpty
INSTRUMENTATION_STATUS_CODE: -2
INSTRUMENTATION_STATUS: class=com.example.LoginTest
INSTRUMENTATION_STATUS: test=skippedCase
INSTRUMENTATION_STATUS_CODE: -3
INSTRUMENTATION_CODE: -1
";
        let report = parse_instrumentation_output(output);
        assert_eq!(report.total, 3);
        assert_eq!(report.passed, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.tests[1].status, AndroidTestStatus::Failed);
        assert!(report.tests[1].stack.as_deref().unwrap().contains("LoginTest.kt:24"));
    }

    #[test]
    fn detects_runner_and_parses_junit_xml_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("build.gradle.kts"),
            "android { defaultConfig { testInstrumentationRunner = \"com.example.CustomRunner\" } }\n",
        )
        .unwrap();
        assert_eq!(
            detect_instrumentation_runner(dir.path(), "com.example.app"),
            "com.example.app.test/com.example.CustomRunner"
        );

        let xml_dir = dir.path().join("results");
        std::fs::create_dir_all(&xml_dir).unwrap();
        std::fs::write(
            xml_dir.join("TEST-com.example.MathTest.xml"),
            r#"<testsuite name="com.example.MathTest">
  <testcase name="adds" classname="com.example.MathTest" time="0.01"/>
  <testcase name="fails" classname="com.example.MathTest" time="0.02">
    <failure message="expected 2">AssertionError: expected 2</failure>
  </testcase>
  <testcase name="ignored" classname="com.example.MathTest"><skipped/></testcase>
</testsuite>"#,
        )
        .unwrap();
        let report = parse_junit_xml_dir(&xml_dir);
        assert_eq!((report.total, report.passed, report.failed, report.skipped), (3, 1, 1, 1));
        assert_eq!(report.tests[1].stack.as_deref(), Some("AssertionError: expected 2"));
    }
}
