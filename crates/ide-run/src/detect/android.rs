//! Auto-detects Android Application Gradle modules (`com.android.application`) and creates a
//! `kind = "android"` run configuration per app module (matching Android Studio's default `app`
//! run configuration).

use crate::RunConfig;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

fn is_android_app_script(script: &str, module_dir: &Path) -> bool {
    if script.contains("com.android.application")
        || script.contains("plugins.android.application")
        || script.contains("plugins.androidApplication")
    {
        return true;
    }
    script.contains("android")
        && script.contains("applicationId")
        && module_dir.join("src/main/AndroidManifest.xml").is_file()
}

fn read_build_script(dir: &Path) -> Option<String> {
    ["build.gradle.kts", "build.gradle"].iter().find_map(|f| fs::read_to_string(dir.join(f)).ok())
}

fn gradle_wrapper(dir: &Path) -> String {
    let name = if cfg!(windows) { "gradlew.bat" } else { "gradlew" };
    let candidate = dir.join(name);
    if candidate.is_file() {
        if cfg!(windows) { ".\\gradlew.bat".into() } else { "./gradlew".into() }
    } else {
        "gradle".into()
    }
}

/// Scans `root` for Android application Gradle modules (skipping Flutter projects whose
/// `android/` subfolder is driven by `flutter run`).
pub(super) fn detect(root: &Path, out: &mut Vec<RunConfig>) {
    if root.join("pubspec.yaml").is_file() {
        return;
    }
    let has_gradle = ["settings.gradle.kts", "settings.gradle", "build.gradle.kts", "build.gradle"]
        .iter()
        .any(|f| root.join(f).is_file());
    if !has_gradle {
        return;
    }

    let mut modules: Vec<(String, String, std::path::PathBuf)> = Vec::new();
    if let Some(script) = read_build_script(root)
        && is_android_app_script(&script, root)
    {
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "app".into());
        modules.push((":".into(), name, root.to_path_buf()));
    }

    if let Ok(entries) = fs::read_dir(root) {
        let mut subdirs: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with('.') && !matches!(n, "build" | "buildSrc" | "gradle"))
            })
            .collect();
        subdirs.sort();
        for dir in subdirs {
            if let Some(script) = read_build_script(&dir)
                && is_android_app_script(&script, &dir)
                && let Some(name) = dir.file_name().and_then(|n| n.to_str())
            {
                modules.push((format!(":{name}"), name.to_owned(), dir));
            }
        }
    }

    let wrapper = gradle_wrapper(root);
    for (module_path, name, mod_dir) in modules {
        let mut params = BTreeMap::new();
        params.insert("module".into(), module_path.clone());
        params.insert("variant".into(), String::new());
        params.insert("device".into(), String::new());
        params.insert("launch".into(), "default".into());
        params.insert("installFlags".into(), "-r -t".into());

        let task = crate::android::assemble_task_for(&module_path, "debug");
        let mut rc =
            super::config(format!("android:{module_path}"), name.clone(), "android", &wrapper, &[task.as_str()]);
        rc.debug_adapter = Some("java".into());
        rc.extras.params = params;
        out.push(rc);

        if mod_dir.join("src/test").is_dir() {
            let unit_task = if module_path == ":" {
                "testDebugUnitTest".to_owned()
            } else {
                format!("{module_path}:testDebugUnitTest")
            };
            out.push(super::config(
                format!("android-unit-test:{module_path}"),
                format!("{name} Unit Tests"),
                "gradle",
                &wrapper,
                &[unit_task.as_str()],
            ));
        }

        if mod_dir.join("src/androidTest").is_dir() {
            let instr_task = if module_path == ":" {
                "connectedDebugAndroidTest".to_owned()
            } else {
                format!("{module_path}:connectedDebugAndroidTest")
            };
            out.push(super::config(
                format!("android-instrumented-test:{module_path}"),
                format!("{name} Instrumented Tests"),
                "gradle",
                &wrapper,
                &[instr_task.as_str()],
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_android_app_module_and_skips_library_and_flutter() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("settings.gradle.kts"), "include(\":app\", \":core\")\n").unwrap();
        fs::create_dir_all(root.join("app/src/test")).unwrap();
        fs::create_dir_all(root.join("app/src/androidTest")).unwrap();
        fs::create_dir_all(root.join("core")).unwrap();
        fs::write(root.join("app/build.gradle.kts"), "plugins { alias(libs.plugins.android.application) }\n").unwrap();
        fs::write(root.join("core/build.gradle.kts"), "plugins { id(\"com.android.library\") }\n").unwrap();

        let mut out = Vec::new();
        detect(root, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].kind, "android");
        assert_eq!(out[0].name, "app");
        assert_eq!(out[0].extras.params.get("module").map(String::as_str), Some(":app"));
        assert_eq!(out[0].debug_adapter.as_deref(), Some("java"));
        assert_eq!(out[1].name, "app Unit Tests");
        assert_eq!(out[1].args, vec![":app:testDebugUnitTest"]);
        assert_eq!(out[2].name, "app Instrumented Tests");
        assert_eq!(out[2].args, vec![":app:connectedDebugAndroidTest"]);

        // Flutter projects own their android/ folder via `flutter run`.
        fs::write(root.join("pubspec.yaml"), "name: demo\n").unwrap();
        let mut flutter_out = Vec::new();
        detect(root, &mut flutter_out);
        assert!(flutter_out.is_empty());
    }
}
