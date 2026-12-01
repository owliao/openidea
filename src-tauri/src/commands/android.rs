//! Logcat tool window: Android devices, iOS Simulators and their logs (`ide-android`).

use crate::state::AppState;
use ide_android::{AndroidAvd, AndroidDebugProcess, AndroidDevice, BootedSimulator, LogcatLine};
use ide_command::desktop_command;
use ide_core::{IdeError, IdeResult, RequestId};
use std::collections::BTreeMap;
use tauri::State;
use tauri::ipc::Channel;

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> IdeResult<T> + Send + 'static) -> IdeResult<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| IdeError::internal(e.to_string()))?
}

/// Devices `adb` knows about, online ones first.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_devices() -> IdeResult<Vec<AndroidDevice>> {
    blocking(ide_android::devices).await
}

/// Configured Android Virtual Devices (`~/.android/avd/*.ini`).
#[desktop_command(trust = outside_restricted)]
#[tauri::command]
#[specta::specta]
pub async fn android_avds() -> IdeResult<Vec<AndroidAvd>> {
    blocking(|| Ok(ide_android::list_avds())).await
}

/// Launches an Android Virtual Device in its own process group.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_avd_launch(name: String, cold_boot: bool) -> IdeResult<()> {
    blocking(move || ide_android::launch_avd(&name, cold_boot, None)).await
}

/// Stops a running Android emulator via `adb emu kill`.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_emulator_stop(serial: String) -> IdeResult<()> {
    blocking(move || ide_android::stop_emulator(&serial, None)).await
}

/// Lists debuggable (JDWP-capable) processes currently running on `serial`.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_debuggable_processes(serial: String) -> IdeResult<Vec<AndroidDebugProcess>> {
    blocking(move || ide_android::adb_debuggable_processes(None, &serial)).await
}

/// Forwards a local TCP port to `jdwp:<pid>` on `serial` and returns the allocated port.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_forward_jdwp(serial: String, pid: u32) -> IdeResult<u16> {
    blocking(move || ide_android::adb_forward_jdwp(None, &serial, pid)).await
}

/// Removes a previously created local TCP forward (`adb forward --remove tcp:<port>`).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_remove_forward(serial: String, port: u16) -> IdeResult<()> {
    blocking(move || ide_android::adb_remove_forward(None, &serial, port)).await
}

/// Lists running processes on `serial` as `PID -> process/package name` (for Logcat `package:` filters).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_process_map(serial: String) -> IdeResult<BTreeMap<u32, String>> {
    blocking(move || ide_android::adb_process_map(None, &serial).map(|m| m.into_iter().collect())).await
}

/// Follows `serial`'s log until the request is cancelled, in batches of lines.
/// `clear` empties the device's buffers first.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_logcat(
    state: State<'_, AppState>,
    request: RequestId,
    serial: String,
    clear: bool,
    on_lines: Channel<Vec<LogcatLine>>,
) -> IdeResult<()> {
    let cancel = state.begin_request(request);
    let result = blocking(move || {
        ide_android::logcat(&serial, clear, &cancel, &mut |batch| {
            let _ = on_lines.send(batch);
        })
    })
    .await;
    state.end_request(request);
    result
}

/// Booted iOS Simulators; always empty off macOS.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn ios_booted_simulators() -> IdeResult<Vec<BootedSimulator>> {
    blocking(ide_android::booted_simulators).await
}

/// Follows simulator `udid`'s unified log until the request is cancelled or it shuts down.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn ios_simulator_log(
    state: State<'_, AppState>,
    request: RequestId,
    udid: String,
    on_lines: Channel<Vec<LogcatLine>>,
) -> IdeResult<()> {
    let cancel = state.begin_request(request);
    let result = blocking(move || {
        ide_android::simulator_log(&udid, &cancel, &mut |batch| {
            let _ = on_lines.send(batch);
        })
    })
    .await;
    state.end_request(request);
    result
}

ide_command::desktop_domain!(
    android_avd_launch,
    android_avds,
    android_debuggable_processes,
    android_devices,
    android_emulator_stop,
    android_forward_jdwp,
    android_logcat,
    android_process_map,
    android_remove_forward,
    ios_booted_simulators,
    ios_simulator_log
);
