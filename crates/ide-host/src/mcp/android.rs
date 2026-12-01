//! Controlled Android Agent MCP tools: devices, screenshots, UI hierarchy inspection,
//! user-confirmed UI input actions, bounded logcat snapshots, and Android Lint diagnostics.
//!
//! Every tool in this module requires a trusted project (`.write()`), so untrusted/Restricted
//! Mode projects never invoke `adb`, `emulator`, or Gradle. State-mutating actions
//! (`android_ui_action` and Gradle execution in `android_run_lint`) additionally request explicit
//! user confirmation via [`Call::confirm`].

use crate::mcp::tool::{Call, Output, Param, ParamType, Tool};
use ide_android::{
    AndroidInstrumentReport, AndroidQuickControl, AndroidTestStatus, AndroidUiNode, LogcatSnapshotQuery,
};
use ide_core::process::prepare;
use ide_core::{IdeError, IdeResult};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DEFAULT_UI_MAX_DEPTH: usize = 12;
const MAX_UI_DEPTH: usize = 32;
const DEFAULT_UI_MAX_NODES: usize = 200;
const MAX_UI_NODES: usize = 500;
const DEFAULT_LOGCAT_LIMIT: usize = 100;
const MAX_LOGCAT_LIMIT: usize = 500;
const DEFAULT_LINT_LIMIT: usize = 100;
const MAX_LINT_LIMIT: usize = 300;
const DEFAULT_SWIPE_MS: u32 = 300;
const MAX_SWIPE_MS: u32 = 10_000;

pub fn tools() -> Vec<Tool> {
    vec![
        android_list_devices(),
        android_capture_screen(),
        android_dump_ui_tree(),
        android_ui_action(),
        android_query_logcat(),
        android_run_lint(),
        android_build_and_run(),
        android_run_tests(),
    ]
}

fn sdk_root_for(call: &Call) -> Option<PathBuf> {
    if !call.project().is_trusted() {
        return None;
    }
    let root = call.root();
    let settings = call.project().settings.effective();
    ide_sdk::apply::setting_path(root, &settings.languages.android.sdk)
        .or_else(|| ide_android::resolve_sdk(None, Some(root)).map(|info| PathBuf::from(info.root)))
}

fn resolve_target_serial(serial: Option<String>, sdk_root: Option<&Path>) -> IdeResult<String> {
    if let Some(s) = serial.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        return Ok(s);
    }
    let devices = ide_android::adb_devices(sdk_root)?;
    let online: Vec<_> = devices.into_iter().filter(|d| d.is_online()).collect();
    match online.as_slice() {
        [one] => Ok(one.serial.clone()),
        [] => Err(IdeError::unavailable(
            "No online Android device found; start an emulator or connect a device, or pass `serial`.",
        )),
        many => {
            let names: Vec<_> = many.iter().map(|d| d.serial.as_str()).collect();
            Err(IdeError::invalid(format!(
                "Multiple online Android devices found ({}); pass `serial` explicitly.",
                names.join(", ")
            )))
        }
    }
}

fn bounded_usize(call: &Call, name: &str, default: usize, min: usize, max: usize) -> IdeResult<usize> {
    match call.opt_i64(name)? {
        None => Ok(default),
        Some(v) if v < min as i64 => Err(IdeError::invalid(format!("{name} must be >= {min}"))),
        Some(v) => Ok((v as usize).min(max)),
    }
}

fn android_list_devices() -> Tool {
    Tool::new(
        "android_list_devices",
        "Lists connected Android devices (physical devices, emulators, and Wi-Fi ADB targets) and configured AVDs. \
Use the returned `serial` with other `android_*` tools when more than one device is online.",
        |call| async move {
            call.project().require_trust()?;
            let sdk_root = sdk_root_for(&call);
            let (devices, avds) = call
                .host()
                .blocking(move || {
                    let devices = ide_android::adb_devices(sdk_root.as_deref())?;
                    let avds = ide_android::list_avds();
                    Ok((devices, avds))
                })
                .await?;
            Output::json(json!({
                "devices": devices,
                "avds": avds,
            }))
        },
    )
    .write()
}

fn android_capture_screen() -> Tool {
    Tool::new(
        "android_capture_screen",
        "Captures a PNG screenshot from a connected Android device via `adb exec-out screencap -p` and saves it to a \
temporary file. Returns the local file `path`, pixel `width` and `height`, byte length, and optionally `base64` PNG \
data when `includeBase64` is true.",
        |call| async move {
            call.project().require_trust()?;
            let serial_arg = call.opt_str("serial")?;
            let include_base64 = call.flag("includeBase64", false)?;
            let sdk_root = sdk_root_for(&call);
            let result = call
                .host()
                .blocking(move || {
                    let serial = resolve_target_serial(serial_arg, sdk_root.as_deref())?;
                    let path = ide_android::adb_screencap(&serial, None, sdk_root.as_deref())?;
                    let bytes = std::fs::read(&path)?;
                    let (width, height) = ide_android::png_dimensions(&bytes).unwrap_or((0, 0));
                    let mut out = json!({
                        "serial": serial,
                        "path": path.to_string_lossy(),
                        "width": width,
                        "height": height,
                        "bytes": bytes.len(),
                    });
                    if include_base64 {
                        out["base64"] = ide_android::encode_base64(&bytes).into();
                    }
                    Ok(out)
                })
                .await?;
            Output::json(result)
        },
    )
    .write()
    .param(Param::optional(
        "serial",
        ParamType::String,
        "Target device serial from `android_list_devices` (defaults to the only online device)",
    ))
    .param(Param::optional(
        "includeBase64",
        ParamType::Boolean,
        "Include base64-encoded PNG data in the response (default false)",
    ))
}

fn compact_ui_node(
    node: &AndroidUiNode,
    depth: usize,
    max_depth: usize,
    clickable_only: bool,
    budget: &mut usize,
    truncated: &mut bool,
) -> Option<Value> {
    if *budget == 0 {
        *truncated = true;
        return None;
    }
    if depth > max_depth {
        *truncated = true;
        return None;
    }

    let mut children = Vec::new();
    for child in &node.children {
        if let Some(c) = compact_ui_node(child, depth + 1, max_depth, clickable_only, budget, truncated) {
            children.push(c);
        }
    }

    if clickable_only && !node.clickable && children.is_empty() {
        return None;
    }
    if *budget == 0 {
        *truncated = true;
        return None;
    }
    *budget -= 1;

    let [l, t, r, b] = node.bounds;
    let mut obj = Map::new();
    obj.insert("className".into(), node.class_name.clone().into());
    if !node.resource_id.is_empty() {
        obj.insert("resourceId".into(), node.resource_id.clone().into());
    }
    if !node.text.is_empty() {
        obj.insert("text".into(), node.text.clone().into());
    }
    if !node.content_desc.is_empty() {
        obj.insert("contentDesc".into(), node.content_desc.clone().into());
    }
    if !node.package_name.is_empty() {
        obj.insert("packageName".into(), node.package_name.clone().into());
    }
    if node.clickable {
        obj.insert("clickable".into(), true.into());
    }
    if node.focused {
        obj.insert("focused".into(), true.into());
    }
    if !node.enabled {
        obj.insert("enabled".into(), false.into());
    }
    obj.insert("bounds".into(), json!([l, t, r, b]));
    obj.insert("center".into(), json!([(l + r) / 2, (t + b) / 2]));
    if !children.is_empty() {
        obj.insert("children".into(), Value::Array(children));
    }
    Some(Value::Object(obj))
}

fn android_dump_ui_tree() -> Tool {
    Tool::new(
        "android_dump_ui_tree",
        "Dumps the current on-screen Android UI hierarchy (`uiautomator dump`, supporting both Views and Jetpack \
Compose semantics) as a compact JSON tree with pixel `bounds` and tap `center` coordinates. Bounded by `maxDepth` \
and `maxNodes` so large screens stay concise.",
        |call| async move {
            call.project().require_trust()?;
            let serial_arg = call.opt_str("serial")?;
            let max_depth = bounded_usize(&call, "maxDepth", DEFAULT_UI_MAX_DEPTH, 1, MAX_UI_DEPTH)?;
            let max_nodes = bounded_usize(&call, "maxNodes", DEFAULT_UI_MAX_NODES, 1, MAX_UI_NODES)?;
            let clickable_only = call.flag("clickableOnly", false)?;
            let sdk_root = sdk_root_for(&call);

            let result = call
                .host()
                .blocking(move || {
                    let serial = resolve_target_serial(serial_arg, sdk_root.as_deref())?;
                    let tree = ide_android::adb_dump_ui_tree(&serial, sdk_root.as_deref())?;
                    let mut budget = max_nodes;
                    let mut truncated = false;
                    let root = tree
                        .as_ref()
                        .and_then(|n| compact_ui_node(n, 0, max_depth, clickable_only, &mut budget, &mut truncated));
                    Ok(json!({
                        "serial": serial,
                        "nodeCount": max_nodes - budget,
                        "truncated": truncated,
                        "root": root,
                    }))
                })
                .await?;
            Output::json(result)
        },
    )
    .write()
    .param(Param::optional(
        "serial",
        ParamType::String,
        "Target device serial from `android_list_devices` (defaults to the only online device)",
    ))
    .param(Param::optional("maxDepth", ParamType::Integer, "Maximum tree depth to return (default 12, max 32)"))
    .param(Param::optional("maxNodes", ParamType::Integer, "Maximum UI nodes to return (default 200, max 500)"))
    .param(Param::optional(
        "clickableOnly",
        ParamType::Boolean,
        "Only keep clickable nodes and their ancestor containers (default false)",
    ))
}

#[derive(Debug, PartialEq, Eq)]
enum UiActionSpec {
    Tap { x: i32, y: i32 },
    Swipe { x1: i32, y1: i32, x2: i32, y2: i32, duration_ms: u32 },
    Text { text: String },
    KeyEvent { keycode: u32, label: String },
}

fn parse_keycode_value(value: Option<&Value>) -> IdeResult<(u32, String)> {
    let Some(val) = value.filter(|v| !v.is_null()) else {
        return Err(IdeError::invalid("`keycode` is required for action `keyevent`"));
    };
    if let Some(n) = val.as_i64() {
        if !(0..=999).contains(&n) {
            return Err(IdeError::invalid("`keycode` must be between 0 and 999"));
        }
        return Ok((n as u32, n.to_string()));
    }
    let Some(s) = val.as_str() else {
        return Err(IdeError::invalid("`keycode` must be an integer or key name (e.g. BACK, HOME, ENTER)"));
    };
    parse_keycode_str(s)
}

fn parse_keycode_str(raw: &str) -> IdeResult<(u32, String)> {
    let trimmed = raw.trim();
    if let Ok(n) = trimmed.parse::<u32>()
        && n <= 999
    {
        return Ok((n, n.to_string()));
    }
    let upper = trimmed.to_ascii_uppercase();
    let canonical = upper.strip_prefix("KEYCODE_").unwrap_or(&upper);
    let code = match canonical {
        "HOME" => 3,
        "BACK" => 4,
        "DPAD_UP" => 19,
        "DPAD_DOWN" => 20,
        "DPAD_LEFT" => 21,
        "DPAD_RIGHT" => 22,
        "DPAD_CENTER" => 23,
        "VOLUME_UP" => 24,
        "VOLUME_DOWN" => 25,
        "POWER" => 26,
        "TAB" => 61,
        "SPACE" => 62,
        "ENTER" => 66,
        "DEL" | "BACKSPACE" => 67,
        "MENU" => 82,
        "ESCAPE" | "ESC" => 111,
        "APP_SWITCH" | "RECENTS" => 187,
        _ => {
            return Err(IdeError::invalid(format!(
                "Unknown keycode `{trimmed}`; pass an Android integer keycode or one of HOME, BACK, ENTER, DEL, TAB, MENU, ESCAPE, APP_SWITCH"
            )));
        }
    };
    Ok((code, format!("{canonical} ({code})")))
}

fn req_i32(args: &Value, name: &str) -> IdeResult<i32> {
    let n = args
        .get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| IdeError::invalid(format!("missing or invalid integer argument `{name}`")))?;
    i32::try_from(n).map_err(|_| IdeError::invalid(format!("`{name}` is out of 32-bit integer range")))
}

fn parse_ui_action(args: &Value) -> IdeResult<UiActionSpec> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(|| IdeError::invalid("missing or invalid argument `action`"))?;
    match action.as_str() {
        "tap" => Ok(UiActionSpec::Tap { x: req_i32(args, "x")?, y: req_i32(args, "y")? }),
        "swipe" => {
            let duration_ms = match args.get("durationMs").filter(|v| !v.is_null()) {
                None => DEFAULT_SWIPE_MS,
                Some(v) => {
                    let n = v.as_i64().ok_or_else(|| IdeError::invalid("durationMs must be an integer"))?;
                    if n < 1 || n > MAX_SWIPE_MS as i64 {
                        return Err(IdeError::invalid(format!("durationMs must be between 1 and {MAX_SWIPE_MS}")));
                    }
                    n as u32
                }
            };
            Ok(UiActionSpec::Swipe {
                x1: req_i32(args, "x1")?,
                y1: req_i32(args, "y1")?,
                x2: req_i32(args, "x2")?,
                y2: req_i32(args, "y2")?,
                duration_ms,
            })
        }
        "text" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| IdeError::invalid("missing or invalid string argument `text`"))?;
            if text.is_empty() || text.chars().any(|c| c.is_control()) {
                return Err(IdeError::invalid("`text` must be non-empty and contain no control characters"));
            }
            Ok(UiActionSpec::Text { text: text.to_owned() })
        }
        "keyevent" => {
            let (keycode, label) = parse_keycode_value(args.get("keycode"))?;
            Ok(UiActionSpec::KeyEvent { keycode, label })
        }
        other => Err(IdeError::invalid(format!(
            "Unsupported action `{other}`; expected one of `tap`, `swipe`, `text`, `keyevent`"
        ))),
    }
}

fn ui_action_summary(spec: &UiActionSpec) -> (String, String) {
    match spec {
        UiActionSpec::Tap { x, y } => (format!("Tap ({x}, {y})"), format!("Action: tap\nCoordinates: ({x}, {y})")),
        UiActionSpec::Swipe { x1, y1, x2, y2, duration_ms } => (
            format!("Swipe ({x1}, {y1}) -> ({x2}, {y2})"),
            format!("Action: swipe\nFrom: ({x1}, {y1})\nTo: ({x2}, {y2})\nDuration: {duration_ms}ms"),
        ),
        UiActionSpec::Text { text } => {
            let preview: String = text.chars().take(60).collect();
            (format!("Input text ({} chars)", text.chars().count()), format!("Action: text\nText: {preview}"))
        }
        UiActionSpec::KeyEvent { label, .. } => {
            (format!("Key event {label}"), format!("Action: keyevent\nKeycode: {label}"))
        }
    }
}

fn android_ui_action() -> Tool {
    Tool::new(
        "android_ui_action",
        "Performs a controlled UI input action on a connected Android device (`tap`, `swipe`, `text`, or `keyevent`). \
Asks the user for confirmation before touching the device (unless brave mode is enabled in IDE settings).",
        |call| async move {
            call.project().require_trust()?;
            let spec = parse_ui_action(&call.args)?;
            let serial_arg = call.opt_str("serial")?;
            let sdk_root = sdk_root_for(&call);
            let serial_preview = serial_arg.clone().unwrap_or_else(|| "default online device".into());
            let (subject, detail) = ui_action_summary(&spec);
            call.confirm(&format!("Android UI: {subject}"), Some(format!("Device: {serial_preview}\n{detail}")))
                .await?;

            let serial = call
                .host()
                .blocking(move || {
                    let serial = resolve_target_serial(serial_arg, sdk_root.as_deref())?;
                    match spec {
                        UiActionSpec::Tap { x, y } => ide_android::adb_ui_tap(&serial, x, y, sdk_root.as_deref())?,
                        UiActionSpec::Swipe { x1, y1, x2, y2, duration_ms } => {
                            ide_android::adb_ui_swipe(&serial, x1, y1, x2, y2, duration_ms, sdk_root.as_deref())?;
                        }
                        UiActionSpec::Text { text } => {
                            ide_android::adb_ui_input_text(&serial, &text, sdk_root.as_deref())?;
                        }
                        UiActionSpec::KeyEvent { keycode, .. } => {
                            ide_android::adb_quick_control(
                                &serial,
                                AndroidQuickControl::KeyEvent { keycode },
                                sdk_root.as_deref(),
                            )?;
                        }
                    }
                    Ok(serial)
                })
                .await?;

            Output::json(json!({ "ok": true, "serial": serial }))
        },
    )
    .write()
    .param(Param::required("action", ParamType::String, "Action kind: `tap`, `swipe`, `text`, or `keyevent`"))
    .param(Param::optional(
        "serial",
        ParamType::String,
        "Target device serial from `android_list_devices` (defaults to the only online device)",
    ))
    .param(Param::optional("x", ParamType::Integer, "Pixel X coordinate for `tap`"))
    .param(Param::optional("y", ParamType::Integer, "Pixel Y coordinate for `tap`"))
    .param(Param::optional("x1", ParamType::Integer, "Start pixel X coordinate for `swipe`"))
    .param(Param::optional("y1", ParamType::Integer, "Start pixel Y coordinate for `swipe`"))
    .param(Param::optional("x2", ParamType::Integer, "End pixel X coordinate for `swipe`"))
    .param(Param::optional("y2", ParamType::Integer, "End pixel Y coordinate for `swipe`"))
    .param(Param::optional("durationMs", ParamType::Integer, "Swipe duration in milliseconds (default 300, max 10000)"))
    .param(Param::optional("text", ParamType::String, "Text to type for `text`"))
    .param(Param::optional(
        "keycode",
        ParamType::String,
        "Android keycode number or name (HOME, BACK, ENTER, DEL, TAB, MENU, ESCAPE, APP_SWITCH) for `keyevent`",
    ))
}

fn android_query_logcat() -> Tool {
    Tool::new(
        "android_query_logcat",
        "Reads a bounded recent snapshot from Android `logcat` (`adb logcat -d -v threadtime`), optionally filtered \
by minimum severity (`V`, `D`, `I`, `W`, `E`, `F`), `tag` substring, or `query` substring (matching tag, message, \
or PID).",
        |call| async move {
            call.project().require_trust()?;
            let serial_arg = call.opt_str("serial")?;
            let limit = bounded_usize(&call, "limit", DEFAULT_LOGCAT_LIMIT, 1, MAX_LOGCAT_LIMIT)?;
            let min_level = call.opt_str("minLevel")?.map(|s| ide_android::parse_logcat_min_level(&s)).transpose()?;
            let tag = call.opt_str("tag")?;
            let query = call.opt_str("query")?;
            let sdk_root = sdk_root_for(&call);

            let result = call
                .host()
                .blocking(move || {
                    let serial = resolve_target_serial(serial_arg, sdk_root.as_deref())?;
                    let snapshot_query =
                        LogcatSnapshotQuery { limit, min_level, tag: tag.as_deref(), query: query.as_deref() };
                    let lines = ide_android::adb_logcat_snapshot(&serial, &snapshot_query, sdk_root.as_deref())?;
                    Ok(json!({
                        "serial": serial,
                        "count": lines.len(),
                        "lines": lines,
                    }))
                })
                .await?;
            Output::json(result)
        },
    )
    .write()
    .param(Param::optional(
        "serial",
        ParamType::String,
        "Target device serial from `android_list_devices` (defaults to the only online device)",
    ))
    .param(Param::optional("limit", ParamType::Integer, "Maximum matching log lines to return (default 100, max 500)"))
    .param(Param::optional("minLevel", ParamType::String, "Minimum logcat priority: V, D, I, W, E, or F"))
    .param(Param::optional("tag", ParamType::String, "Case-insensitive substring filter on the logcat tag"))
    .param(Param::optional(
        "query",
        ParamType::String,
        "Case-insensitive substring filter matching tag, message, or exact PID",
    ))
}

fn android_run_lint() -> Tool {
    Tool::new(
        "android_run_lint",
        "Runs Gradle Android Lint (`:<module>:lint<Variant>`) and returns parsed lint issues, or reads the latest \
existing XML report when `runGradle` is false. Asks for user confirmation before invoking Gradle.",
        |call| async move {
            call.project().require_trust()?;
            let module = call.opt_str("module")?.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| ":app".into());
            let variant = call.opt_str("variant")?.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "debug".into());
            let run_gradle = call.flag("runGradle", true)?;
            let limit = bounded_usize(&call, "limit", DEFAULT_LINT_LIMIT, 1, MAX_LINT_LIMIT)?;
            let task = ide_android::lint_task_for(&module, &variant);

            let issues = if run_gradle {
                call.confirm(&format!("Run Android Lint ({task})"), Some(format!("Gradle task: {task}"))).await?;
                crate::ops::android::android_run_lint(&call.host(), call.window(), module.clone(), variant.clone())
                    .await?
            } else {
                crate::ops::android::android_lint_report(&call.host(), call.window(), module.clone(), variant.clone())
                    .await?
            };

            let total = issues.len();
            let truncated = total > limit;
            let items: Vec<_> = issues.into_iter().take(limit).collect();
            Output::json(json!({
                "module": module,
                "variant": variant,
                "task": task,
                "total": total,
                "truncated": truncated,
                "issues": items,
            }))
        },
    )
    .write()
    .param(Param::optional("module", ParamType::String, "Gradle module path, e.g. `:app` (default `:app`)"))
    .param(Param::optional("variant", ParamType::String, "Build variant name, e.g. `debug` (default `debug`)"))
    .param(Param::optional(
        "runGradle",
        ParamType::Boolean,
        "Run Gradle lint task first (default true); set false to only read the existing XML report",
    ))
    .param(Param::optional("limit", ParamType::Integer, "Maximum lint issues to return (default 100, max 300)"))
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn module_task(module: &str, task_suffix: &str) -> String {
    let prefix = module.trim_end_matches(':');
    if prefix.is_empty() { format!(":{task_suffix}") } else { format!("{prefix}:{task_suffix}") }
}

fn gradle_invocation(
    root: &Path,
    mod_dir: &Path,
    settings: &ide_core::settings::Settings,
) -> (PathBuf, BTreeMap<String, String>) {
    let gradle_cmd = ide_sdk::apply::gradle_command(root, root, settings);
    let gradle_cmd_str = gradle_cmd.to_string_lossy().into_owned();
    let release = ide_sdk::java::project_java_version(mod_dir);
    let mut env = ide_sdk::apply::gradle_build_env(root, root, &gradle_cmd_str, settings, release);
    if let Some(sdk) = ide_sdk::apply::setting_path(root, &settings.languages.android.sdk)
        .or_else(|| ide_android::resolve_sdk(None, Some(root)).map(|info| PathBuf::from(info.root)))
    {
        let s = sdk.to_string_lossy().into_owned();
        env.entry("ANDROID_HOME".into()).or_insert_with(|| s.clone());
        env.entry("ANDROID_SDK_ROOT".into()).or_insert(s);
    }
    (gradle_cmd, env)
}

fn summarize_output_tail(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let detail = if !stderr.is_empty() { stderr } else { stdout };
    let lines: Vec<&str> = detail.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(12)..].join("\n")
}

fn android_build_and_run() -> Tool {
    Tool::new(
        "android_build_and_run",
        "Builds an Android module variant (`:<module>:assemble<Variant>`), installs the ABI-matching APK onto a \
connected Android device via `adb install -r -t`, and launches its main (or specified) Activity. Asks for user \
confirmation before invoking Gradle and deploying to the device.",
        |call| async move {
            call.project().require_trust()?;
            let module = call.opt_str("module")?.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| ":app".into());
            let variant = call.opt_str("variant")?.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "debug".into());
            let serial_arg = call.opt_str("serial")?;
            let activity_arg = call.opt_str("activity")?.filter(|s| !s.trim().is_empty());
            let clear_data = call.flag("clearData", false)?;
            let task = module_task(&module, &format!("assemble{}", capitalize_first(&variant)));
            let serial_preview = serial_arg.clone().unwrap_or_else(|| "default online device".into());

            let detail = format!(
                "Gradle task: {task}\nDevice: {serial_preview}{}",
                if clear_data { "\nClear app data: yes" } else { "" }
            );
            call.confirm(&format!("Build and run Android app ({task})"), Some(detail)).await?;

            let root = call.root().to_path_buf();
            let settings = call.project().settings.effective();
            let sdk_root = sdk_root_for(&call);
            let cancel = call.cancel.clone();

            let result = call
                .host()
                .blocking(move || {
                    let mod_dir = ide_run::android::module_dir_for(&root, &module);
                    let serial = resolve_target_serial(serial_arg, sdk_root.as_deref())?;
                    let (gradle_cmd, env) = gradle_invocation(&root, &mod_dir, &settings);

                    let mut cmd = Command::new(&gradle_cmd);
                    cmd.arg(&task)
                        .current_dir(&root)
                        .envs(&env)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    let build_out = prepare(&mut cmd).output()?;
                    if !build_out.status.success() {
                        let summary = summarize_output_tail(&build_out);
                        return Err(IdeError::unavailable(if summary.is_empty() {
                            format!("Gradle task {task} failed ({})", build_out.status)
                        } else {
                            summary
                        }));
                    }

                    let preferred_abi =
                        ide_android::device_props(&serial, sdk_root.as_deref()).ok().and_then(|p| p.abi);
                    let built =
                        ide_android::find_built_apk(&mod_dir, &variant, preferred_abi.as_deref()).ok_or_else(|| {
                            IdeError::not_found(format!(
                                "No APK found under {}/build/outputs/apk after running {task}",
                                mod_dir.display()
                            ))
                        })?;

                    let install_flags = vec!["-r".to_owned(), "-t".to_owned()];
                    let install_output =
                        ide_android::adb_install(sdk_root.as_deref(), &serial, &built.path, &install_flags, &cancel)?;

                    let detected =
                        ide_android::find_launcher_activity(&mod_dir, &variant, built.application_id.as_deref());
                    let application_id =
                        built.application_id.clone().or_else(|| detected.as_ref().map(|(pkg, _)| pkg.clone()));
                    let component = match (&activity_arg, &application_id, detected) {
                        (Some(act), _, _) if act.contains('/') => act.clone(),
                        (Some(act), Some(pkg), _) => ide_android::format_component(pkg, act),
                        (None, _, Some((_, comp))) => comp,
                        _ => {
                            return Err(IdeError::not_found(
                                "Could not determine launcher Activity; pass `activity` explicitly.",
                            ));
                        }
                    };

                    if clear_data && let Some(ref pkg) = application_id {
                        ide_android::adb_clear_data(sdk_root.as_deref(), &serial, pkg, &cancel)?;
                    }
                    let launch_output =
                        ide_android::adb_launch_activity(sdk_root.as_deref(), &serial, &component, false, &cancel)?;

                    Ok(json!({
                        "serial": serial,
                        "module": module,
                        "variant": variant,
                        "task": task,
                        "apkPath": built.path.to_string_lossy(),
                        "applicationId": application_id,
                        "component": component,
                        "installOutput": install_output,
                        "launchOutput": launch_output,
                        "launched": true,
                    }))
                })
                .await?;

            Output::json(result)
        },
    )
    .write()
    .param(Param::optional("module", ParamType::String, "Gradle module path, e.g. `:app` (default `:app`)"))
    .param(Param::optional("variant", ParamType::String, "Build variant name, e.g. `debug` (default `debug`)"))
    .param(Param::optional(
        "serial",
        ParamType::String,
        "Target device serial from `android_list_devices` (defaults to the only online device)",
    ))
    .param(Param::optional(
        "activity",
        ParamType::String,
        "Optional Activity name or `pkg/.Activity` component (defaults to the Manifest launcher Activity)",
    ))
    .param(Param::optional(
        "clearData",
        ParamType::Boolean,
        "Clear app data (`pm clear`) before launching (default false)",
    ))
}

fn format_test_report_json(
    kind: &str,
    module: &str,
    variant: &str,
    task: &str,
    ok: bool,
    report: AndroidInstrumentReport,
    tail: Option<String>,
) -> Value {
    // Prioritize failures first so bounded results always surface actionable errors.
    let mut tests = report.tests;
    tests.sort_by_key(|t| matches!(t.status, AndroidTestStatus::Passed));
    let truncated = tests.len() > 200;
    tests.truncate(200);
    json!({
        "kind": kind,
        "module": module,
        "variant": variant,
        "task": task,
        "ok": ok && report.failed == 0,
        "passed": report.passed,
        "failed": report.failed,
        "skipped": report.skipped,
        "total": report.total,
        "shortMsg": report.short_msg,
        "truncated": truncated,
        "tests": tests,
        "outputTail": tail,
    })
}

fn android_run_tests() -> Tool {
    Tool::new(
        "android_run_tests",
        "Runs Android JVM unit tests (`kind = \"unit\"`, Gradle `test<Variant>UnitTest`) or on-device instrumented \
tests (`kind = \"instrumented\"`, Gradle `connected<Variant>AndroidTest` or direct `adb shell am instrument -w -r` \
when `directInstrument = true`). Returns structured pass/fail/skip counts and failing test stacktraces. Asks for \
user confirmation before executing Gradle or device tests.",
        |call| async move {
            call.project().require_trust()?;
            let kind = call
                .opt_str("kind")?
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unit".into());
            if kind != "unit" && kind != "instrumented" {
                return Err(IdeError::invalid(format!(
                    "Invalid test kind `{kind}`; expected `unit` or `instrumented`"
                )));
            }
            let module = call.opt_str("module")?.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| ":app".into());
            let variant = call.opt_str("variant")?.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "debug".into());
            let class_name = call.opt_str("className")?.filter(|s| !s.trim().is_empty());
            let method = call.opt_str("method")?.filter(|s| !s.trim().is_empty());
            let serial_arg = call.opt_str("serial")?.filter(|s| !s.trim().is_empty());
            let direct_instrument = call.flag("directInstrument", false)?;
            let app_id_arg = call.opt_str("applicationId")?.filter(|s| !s.trim().is_empty());

            let cap_variant = capitalize_first(&variant);
            let task = if kind == "unit" {
                module_task(&module, &format!("test{cap_variant}UnitTest"))
            } else if direct_instrument {
                "adb shell am instrument".into()
            } else {
                module_task(&module, &format!("connected{cap_variant}AndroidTest"))
            };

            let selector = match (&class_name, &method) {
                (Some(c), Some(m)) if kind == "instrumented" => Some(format!("{c}#{m}")),
                (Some(c), Some(m)) => Some(format!("{c}.{m}")),
                (Some(c), None) => Some(c.clone()),
                _ => None,
            };
            let mut detail = format!("Kind: {kind}\nRunner: {task}");
            if let Some(ref sel) = selector {
                detail.push_str(&format!("\nFilter: {sel}"));
            }
            if let Some(ref s) = serial_arg {
                detail.push_str(&format!("\nDevice: {s}"));
            }
            call.confirm(&format!("Run Android {kind} tests ({task})"), Some(detail)).await?;

            let root = call.root().to_path_buf();
            let settings = call.project().settings.effective();
            let sdk_root = sdk_root_for(&call);

            let result = call
                .host()
                .blocking(move || {
                    let mod_dir = ide_run::android::module_dir_for(&root, &module);

                    if kind == "instrumented" && direct_instrument {
                        let serial = resolve_target_serial(serial_arg, sdk_root.as_deref())?;
                        let app_id = app_id_arg
                            .or_else(|| ide_android::find_built_apk(&mod_dir, &variant, None).and_then(|b| b.application_id))
                            .or_else(|| ide_android::find_launcher_activity(&mod_dir, &variant, None).map(|(p, _)| p))
                            .ok_or_else(|| {
                                IdeError::invalid(
                                    "Could not determine applicationId for direct instrumentation; pass `applicationId`.",
                                )
                            })?;
                        let runner = ide_android::detect_instrumentation_runner(&mod_dir, &app_id);
                        let report =
                            ide_android::adb_run_instrument(&serial, &runner, selector.as_deref(), sdk_root.as_deref())?;
                        let ok = report.failed == 0 && report.short_msg.is_none();
                        return Ok(format_test_report_json(&kind, &module, &variant, &runner, ok, report, None));
                    }

                    let (gradle_cmd, mut env) = gradle_invocation(&root, &mod_dir, &settings);
                    if kind == "instrumented"
                        && let Some(ref serial) = serial_arg
                    {
                        env.insert("ANDROID_SERIAL".into(), serial.clone());
                    }

                    let mut cmd = Command::new(&gradle_cmd);
                    cmd.arg(&task);
                    if let Some(ref sel) = selector {
                        if kind == "unit" {
                            cmd.args(["--tests", sel]);
                        } else {
                            cmd.arg(format!("-Pandroid.testInstrumentationRunnerArguments.class={sel}"));
                        }
                    }
                    cmd.current_dir(&root)
                        .envs(&env)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    let output = prepare(&mut cmd).output()?;

                    let results_dir = if kind == "unit" {
                        mod_dir.join(format!("build/test-results/test{cap_variant}UnitTest"))
                    } else {
                        mod_dir.join("build/outputs/androidTest-results/connected")
                    };
                    let report = ide_android::parse_junit_xml_dir(&results_dir);
                    let tail = (!output.status.success()).then(|| summarize_output_tail(&output));
                    if !output.status.success() && report.total == 0 {
                        let summary = tail.unwrap_or_else(|| format!("Gradle task {task} failed ({})", output.status));
                        return Err(IdeError::unavailable(summary));
                    }
                    Ok(format_test_report_json(
                        &kind,
                        &module,
                        &variant,
                        &task,
                        output.status.success(),
                        report,
                        tail,
                    ))
                })
                .await?;

            Output::json(result)
        },
    )
    .write()
    .param(Param::optional(
        "kind",
        ParamType::String,
        "Test kind: `unit` (JVM unit tests, default) or `instrumented` (device/emulator tests)",
    ))
    .param(Param::optional("module", ParamType::String, "Gradle module path, e.g. `:app` (default `:app`)"))
    .param(Param::optional("variant", ParamType::String, "Build variant name, e.g. `debug` (default `debug`)"))
    .param(Param::optional("className", ParamType::String, "Optional fully-qualified test class filter"))
    .param(Param::optional("method", ParamType::String, "Optional test method name filter (requires `className`)"))
    .param(Param::optional(
        "serial",
        ParamType::String,
        "Optional target device serial for `instrumented` tests",
    ))
    .param(Param::optional(
        "directInstrument",
        ParamType::Boolean,
        "For `instrumented` tests, run `adb shell am instrument -w -r` directly without rebuilding (default false)",
    ))
    .param(Param::optional(
        "applicationId",
        ParamType::String,
        "Optional applicationId override when `directInstrument` is true",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_node(id: u32, text: &str, clickable: bool, children: Vec<AndroidUiNode>) -> AndroidUiNode {
        AndroidUiNode {
            id,
            class_name: "android.widget.Button".into(),
            resource_id: if clickable { "com.example:id/btn".into() } else { String::new() },
            text: text.into(),
            content_desc: String::new(),
            package_name: "com.example".into(),
            clickable,
            enabled: true,
            focused: false,
            bounds: [10, 20, 110, 80],
            children,
        }
    }

    #[test]
    fn compacts_ui_tree_computes_center_and_enforces_budget() {
        let leaf1 = sample_node(2, "Save", true, vec![]);
        let leaf2 = sample_node(3, "Cancel", false, vec![]);
        let root = sample_node(1, "", false, vec![leaf1, leaf2]);

        let mut budget = 10;
        let mut truncated = false;
        let compact = compact_ui_node(&root, 0, 5, true, &mut budget, &mut truncated).unwrap();
        assert!(!truncated);
        assert_eq!(compact["center"], json!([60, 50]));
        let kids = compact["children"].as_array().unwrap();
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0]["text"], "Save");
        assert!(kids[0].get("contentDesc").is_none());

        let mut small_budget = 1;
        let mut was_truncated = false;
        let _ = compact_ui_node(&root, 0, 5, false, &mut small_budget, &mut was_truncated);
        assert!(was_truncated);
    }

    #[test]
    fn parses_ui_actions_and_keycodes() {
        assert_eq!(
            parse_ui_action(&json!({"action": "tap", "x": 120, "y": 340})).unwrap(),
            UiActionSpec::Tap { x: 120, y: 340 }
        );
        assert_eq!(
            parse_ui_action(&json!({"action": "swipe", "x1": 10, "y1": 20, "x2": 30, "y2": 40})).unwrap(),
            UiActionSpec::Swipe { x1: 10, y1: 20, x2: 30, y2: 40, duration_ms: DEFAULT_SWIPE_MS }
        );
        assert_eq!(
            parse_ui_action(&json!({"action": "text", "text": "hello"})).unwrap(),
            UiActionSpec::Text { text: "hello".into() }
        );
        assert_eq!(
            parse_ui_action(&json!({"action": "keyevent", "keycode": "BACK"})).unwrap(),
            UiActionSpec::KeyEvent { keycode: 4, label: "BACK (4)".into() }
        );
        assert_eq!(
            parse_ui_action(&json!({"action": "keyevent", "keycode": 66})).unwrap(),
            UiActionSpec::KeyEvent { keycode: 66, label: "66".into() }
        );
        assert!(parse_ui_action(&json!({"action": "text", "text": "a\nb"})).is_err());
        assert!(parse_ui_action(&json!({"action": "bogus"})).is_err());
        assert!(parse_keycode_str("NOT_A_KEY").is_err());
    }

    #[test]
    fn every_android_mcp_tool_requires_trust() {
        let listed = tools();
        assert_eq!(listed.len(), 8);
        for t in listed {
            assert!(!t.metadata.read_only, "{} must not be exposed in Restricted Mode", t.metadata.name);
        }
    }

    #[test]
    fn builds_gradle_task_names_and_prioritizes_test_failures() {
        assert_eq!(module_task(":app", "assembleDebug"), ":app:assembleDebug");
        assert_eq!(module_task(":", "testDebugUnitTest"), ":testDebugUnitTest");
        let report = AndroidInstrumentReport {
            passed: 1,
            failed: 1,
            skipped: 0,
            total: 2,
            short_msg: None,
            tests: vec![
                ide_android::AndroidTestCaseResult {
                    class_name: "A".into(),
                    test_name: "ok".into(),
                    status: AndroidTestStatus::Passed,
                    stack: None,
                },
                ide_android::AndroidTestCaseResult {
                    class_name: "A".into(),
                    test_name: "boom".into(),
                    status: AndroidTestStatus::Failed,
                    stack: Some("AssertionError".into()),
                },
            ],
        };
        let v = format_test_report_json("unit", ":app", "debug", ":app:testDebugUnitTest", false, report, None);
        assert_eq!(v["ok"], false);
        assert_eq!(v["tests"][0]["testName"], "boom");
    }
}
