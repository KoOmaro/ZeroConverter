// ==============================================================================
// OWNERSHIP:
//   Async IPC commands for continuous auto-convert ("watch") folders in Settings.
//   Disk scanning, badge icon generation, and `SHChangeNotify` run on Tauri's
//   blocking pool so the Win32 main UI thread never stalls.
//   Security boundary: `watch_folders_open_folder` accepts only a stored rule ID,
//   never a renderer-supplied filesystem path.
// ==============================================================================
use crate::i18n::tr;
use crate::settings::WatchFolderRule;
use crate::watch_folders::{self, WatchFoldersStatus};
use std::path::Path;
use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;

async fn blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn watch_folders_status(app: AppHandle) -> Result<WatchFoldersStatus, String> {
    blocking(move || Ok(watch_folders::state(&app).status())).await
}

#[tauri::command]
pub async fn watch_folders_set_enabled(app: AppHandle, enabled: bool) -> Result<(), String> {
    blocking(move || watch_folders::state(&app).set_enabled(&app, enabled)).await
}

#[tauri::command]
pub async fn watch_folders_set_badges(app: AppHandle, enabled: bool) -> Result<(), String> {
    blocking(move || watch_folders::state(&app).set_folder_badges(&app, enabled)).await
}

#[tauri::command]
pub async fn watch_folders_save_rule(
    app: AppHandle,
    rule: WatchFolderRule,
    convert_existing: Option<bool>,
) -> Result<WatchFolderRule, String> {
    blocking(move || {
        watch_folders::state(&app).upsert_rule(&app, rule, convert_existing.unwrap_or(false))
    })
    .await
}

#[tauri::command]
pub async fn watch_folders_remove_rule(app: AppHandle, id: String) -> Result<(), String> {
    blocking(move || watch_folders::state(&app).remove_rule(&app, &id)).await
}

#[tauri::command]
pub async fn watch_folders_scan_now(app: AppHandle, id: String) -> Result<(), String> {
    blocking(move || watch_folders::state(&app).scan_rule_now(&id)).await
}

#[tauri::command]
pub async fn watch_folders_open_folder(app: AppHandle, id: String) -> Result<(), String> {
    blocking(move || {
        let status = watch_folders::state(&app).status();
        let entry = status
            .rules
            .into_iter()
            .find(|r| r.rule.id == id)
            .ok_or_else(|| tr("autoConvert.errRuleNotFound", &[]))?;
        let raw = Path::new(&entry.rule.path);
        if !raw.is_dir() {
            return Err(tr("autoConvert.errFolderMissing", &[]));
        }
        let canon =
            dunce::canonicalize(raw).map_err(|_| tr("autoConvert.errFolderMissing", &[]))?;
        if !canon.is_dir() {
            return Err(tr("autoConvert.errFolderMissing", &[]));
        }
        app.opener()
            .open_path(canon.to_string_lossy(), None::<&str>)
            .map_err(|e| e.to_string())
    })
    .await
}
