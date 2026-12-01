//! Project-scoped Android host operations (pure-Rust `res/` resource indexing and resolution).
//! Runs on the project host so both desktop and remote (`openidea-server`) windows work identically.

use crate::Host;
use ide_android::AndroidResourceEntry;
use ide_command::command;
use ide_core::IdeResult;

/// Indexes all Android `res/` declarations in the open project (pure disk scan; safe in restricted mode).
#[command(trust = always)]
pub async fn android_resources(host: &Host, window: &str) -> IdeResult<Vec<AndroidResourceEntry>> {
    let root = host.project(window)?.root.clone();
    super::blocking(move || Ok(ide_android::index_project_resources(&root))).await
}

/// Resolves all Android resource declarations matching `(res_type, name)` in the open project.
#[command(trust = always)]
pub async fn android_resolve_resource(
    host: &Host,
    window: &str,
    res_type: String,
    name: String,
) -> IdeResult<Vec<AndroidResourceEntry>> {
    let root = host.project(window)?.root.clone();
    super::blocking(move || Ok(ide_android::resolve_project_resource(&root, &res_type, &name))).await
}

ide_command::domain!(android: android_resources, android_resolve_resource);
