//! Logcat tool window: Android devices, iOS Simulators and their logs (`ide-android`).

use crate::state::AppState;
use ide_android::{
    AndroidAvd, AndroidDebugProcess, AndroidDevice, AndroidDeviceProps, AndroidLiveInput, AndroidMdnsService,
    AndroidQuickControl, AndroidScreenFrame, AndroidSystemImage, AndroidUiSnapshot, BootedSimulator, DeviceFileEntry,
    LogcatLine,
};
use ide_command::desktop_command;
use ide_core::ipc_path::IpcPath;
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

/// Reads runtime properties (Android release, API level, ABI, AVD name) of a connected device.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_device_props(serial: String) -> IdeResult<AndroidDeviceProps> {
    blocking(move || ide_android::device_props(&serial, None)).await
}

/// Lists installed Android system images under `<sdk>/system-images/`.
#[desktop_command(trust = outside_restricted)]
#[tauri::command]
#[specta::specta]
pub async fn android_avd_system_images() -> IdeResult<Vec<AndroidSystemImage>> {
    blocking(|| Ok(ide_android::list_system_images(None))).await
}

/// Creates a new Android Virtual Device via `avdmanager create avd`.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_avd_create(name: String, system_image: String, device: Option<String>) -> IdeResult<()> {
    blocking(move || ide_android::create_avd(&name, &system_image, device.as_deref(), None)).await
}

/// Wipes user data and snapshots of a stopped AVD.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_avd_wipe(name: String) -> IdeResult<()> {
    blocking(move || ide_android::wipe_avd_data(&name)).await
}

/// Deletes an AVD (`<name>.ini` and `<name>.avd/`).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_avd_delete(name: String) -> IdeResult<()> {
    blocking(move || ide_android::delete_avd(&name)).await
}

/// Pairs with an Android 11+ device over Wi-Fi (`adb pair <host:port> <code>`).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_adb_pair(host_port: String, code: String) -> IdeResult<String> {
    blocking(move || ide_android::adb_pair(&host_port, &code, None)).await
}

/// Connects to an Android device over TCP/IP (`adb connect <host:port>`).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_adb_connect(host_port: String) -> IdeResult<String> {
    blocking(move || ide_android::adb_connect(&host_port, None)).await
}

/// Disconnects a networked Android device (`adb disconnect <host:port>`).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_adb_disconnect(host_port: String) -> IdeResult<String> {
    blocking(move || ide_android::adb_disconnect(&host_port, None)).await
}

/// Captures a PNG screenshot from `serial` and returns the saved file path.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_screencap(serial: String) -> IdeResult<IpcPath> {
    blocking(move || ide_android::adb_screencap(&serial, None, None).map(IpcPath)).await
}

/// Captures a combined screenshot + `uiautomator` UI hierarchy snapshot for Layout Inspector.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_ui_snapshot(serial: String) -> IdeResult<AndroidUiSnapshot> {
    blocking(move || ide_android::adb_ui_snapshot(&serial, None)).await
}

/// Dumps an Android app's ART heap snapshot (`.hprof`) and pulls it locally for heap analysis.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_dump_heap(serial: String, process: String) -> IdeResult<IpcPath> {
    blocking(move || ide_android::adb_dump_heap(&serial, &process, None).map(IpcPath)).await
}

/// Runs a quick device control command (dark mode, layout bounds, keyevent) on `serial`.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_device_quick_control(serial: String, control: AndroidQuickControl) -> IdeResult<()> {
    blocking(move || ide_android::adb_quick_control(&serial, control, None)).await
}

/// Lists files inside a directory on an Android device (optionally via `run-as <package>`).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_device_fs_list(
    serial: String,
    remote_path: String,
    run_as_pkg: Option<String>,
) -> IdeResult<Vec<DeviceFileEntry>> {
    blocking(move || ide_android::device_fs_list(&serial, &remote_path, run_as_pkg.as_deref(), None)).await
}

/// Pulls a file from an Android device to `local_path` (or a temporary cache path when omitted).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_device_fs_pull(
    serial: String,
    remote_path: String,
    local_path: Option<String>,
    run_as_pkg: Option<String>,
) -> IdeResult<IpcPath> {
    blocking(move || {
        let dest = local_path.as_deref().map(std::path::Path::new);
        ide_android::device_fs_pull(&serial, &remote_path, dest, run_as_pkg.as_deref(), None).map(IpcPath)
    })
    .await
}

/// Pushes a local file to `remote_path` on an Android device.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_device_fs_push(
    serial: String,
    local_path: String,
    remote_path: String,
    run_as_pkg: Option<String>,
) -> IdeResult<()> {
    blocking(move || {
        ide_android::device_fs_push(
            &serial,
            std::path::Path::new(&local_path),
            &remote_path,
            run_as_pkg.as_deref(),
            None,
        )
    })
    .await
}

/// Creates a directory on an Android device.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_device_fs_mkdir(serial: String, remote_path: String, run_as_pkg: Option<String>) -> IdeResult<()> {
    blocking(move || ide_android::device_fs_mkdir(&serial, &remote_path, run_as_pkg.as_deref(), None)).await
}

/// Deletes a file or directory on an Android device.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_device_fs_delete(
    serial: String,
    remote_path: String,
    run_as_pkg: Option<String>,
) -> IdeResult<()> {
    blocking(move || ide_android::device_fs_delete(&serial, &remote_path, run_as_pkg.as_deref(), None)).await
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

/// Lists discovered ADB wireless mDNS services (`adb mdns services`).
#[desktop_command(trust = outside_restricted)]
#[tauri::command]
#[specta::specta]
pub async fn android_mdns_services() -> IdeResult<Vec<AndroidMdnsService>> {
    blocking(|| ide_android::adb_mdns_services(None)).await
}

/// Switches a USB-connected Android device to TCP/IP mode (`adb -s <serial> tcpip <port>`).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_adb_tcpip(serial: String, port: u16) -> IdeResult<String> {
    blocking(move || ide_android::adb_tcpip(&serial, port, None)).await
}

/// Starts recording `serial`'s screen to a temporary device `.mp4`.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_screenrecord_start(serial: String) -> IdeResult<String> {
    blocking(move || ide_android::adb_screenrecord_start(&serial, None)).await
}

/// Stops an active screen recording on `serial` and returns the pulled local `.mp4` path.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_screenrecord_stop(serial: String) -> IdeResult<IpcPath> {
    blocking(move || ide_android::adb_screenrecord_stop(&serial, None).map(IpcPath::from)).await
}

/// Clones an existing AVD to a new AVD name.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_avd_clone(source_name: String, new_name: String) -> IdeResult<AndroidAvd> {
    blocking(move || ide_android::clone_avd(&source_name, &new_name)).await
}

/// Returns the `config.ini` path for AVD `name` so it can be opened directly in the editor.
#[desktop_command(trust = outside_restricted)]
#[tauri::command]
#[specta::specta]
pub async fn android_avd_config_path(name: String) -> IdeResult<IpcPath> {
    blocking(move || ide_android::avd_config_path(&name).map(IpcPath::from)).await
}

/// Renames or moves a file or directory on `serial` (`mv`).
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_device_fs_rename(
    serial: String,
    old_path: String,
    new_path: String,
    run_as_package: Option<String>,
) -> IdeResult<()> {
    blocking(move || ide_android::device_fs_rename(&serial, &old_path, &new_path, run_as_package.as_deref(), None))
        .await
}

/// Streams live screen frames from `serial` until `request` is cancelled.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_screen_mirror(
    state: State<'_, AppState>,
    request: RequestId,
    serial: String,
    max_dim: Option<u32>,
    prefer_h264: Option<bool>,
    on_frame: Channel<AndroidScreenFrame>,
) -> IdeResult<()> {
    let cancel = state.begin_request(request);
    let use_h264 = prefer_h264.unwrap_or(true);
    let result = blocking(move || {
        ide_android::stream_device_screen(&serial, max_dim, use_h264, &cancel, None, &mut |frame| {
            let _ = on_frame.send(frame);
        })
    })
    .await;
    state.end_request(request);
    result
}

/// Sends a touch tap at native device pixel coordinates `(x, y)` on `serial`.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_ui_tap(serial: String, x: i32, y: i32) -> IdeResult<()> {
    blocking(move || ide_android::adb_ui_tap(&serial, x, y, None)).await
}

/// Sends a swipe/drag/long-press gesture from `(x1, y1)` to `(x2, y2)` over `duration_ms` on `serial`.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_ui_swipe(serial: String, x1: i32, y1: i32, x2: i32, y2: i32, duration_ms: u32) -> IdeResult<()> {
    blocking(move || ide_android::adb_ui_swipe(&serial, x1, y1, x2, y2, duration_ms, None)).await
}

/// Types text into the focused input field on `serial`.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_ui_input_text(serial: String, text: String) -> IdeResult<()> {
    blocking(move || ide_android::adb_ui_input_text(&serial, &text, None)).await
}

/// Streams a low-latency touch, scroll, key, or text input event to `serial` via the persistent
/// `InputAgent` daemon. Returns `true` if delivered directly, or `false` if unavailable.
#[desktop_command(trust = trusted)]
#[tauri::command]
#[specta::specta]
pub async fn android_live_input(serial: String, input: AndroidLiveInput) -> IdeResult<bool> {
    blocking(move || ide_android::send_live_input(&serial, input, None)).await
}

ide_command::desktop_domain!(
    android_adb_connect,
    android_adb_disconnect,
    android_adb_pair,
    android_adb_tcpip,
    android_avd_clone,
    android_avd_config_path,
    android_avd_create,
    android_avd_delete,
    android_avd_launch,
    android_avd_system_images,
    android_avd_wipe,
    android_avds,
    android_debuggable_processes,
    android_device_fs_delete,
    android_device_fs_list,
    android_device_fs_mkdir,
    android_device_fs_pull,
    android_device_fs_push,
    android_device_fs_rename,
    android_device_props,
    android_device_quick_control,
    android_devices,
    android_dump_heap,
    android_emulator_stop,
    android_forward_jdwp,
    android_live_input,
    android_logcat,
    android_mdns_services,
    android_process_map,
    android_remove_forward,
    android_screen_mirror,
    android_screencap,
    android_screenrecord_start,
    android_screenrecord_stop,
    android_ui_input_text,
    android_ui_snapshot,
    android_ui_swipe,
    android_ui_tap,
    ios_booted_simulators,
    ios_simulator_log
);
