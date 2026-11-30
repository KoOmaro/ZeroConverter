// ==============================================================================
// OWNERSHIP:
//   IPC commands for continuous auto-convert ("watch") folders in Settings.
//   Security boundary: `watch_folders_open_folder` accepts only a stored rule ID,
//   never a renderer-supplied filesystem path.
// ==============================================================================
use crate::settings::WatchFolderRule;
use crate::watch_folders::{self, WatchFoldersStatus};
use std::path::Path;
use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;

#[tauri::command]
pub fn watch_folders_status(app: AppHandle) -> WatchFoldersStatus {
    watch_folders::state(&app).status()
}

#[tauri::command]
pub fn watch_folders_set_enabled(app: AppHandle, enabled: bool) -> Result<(), String> {
    watch_folders::state(&app).set_enabled(&app, enabled)
}

#[tauri::command]
pub fn watch_folders_set_badges(app: AppHandle, enabled: bool) -> Result<(), String> {
    watch_folders::state(&app).set_folder_badges(&app, enabled)
}

#[tauri::command]
pub fn watch_folders_save_rule(
    app: AppHandle,
    rule: WatchFolderRule,
    convert_existing: Option<bool>,
) -> Result<WatchFolderRule, String> {
    watch_folders::state(&app).upsert_rule(&app, rule, convert_existing.unwrap_or(false))
}

#[tauri::command]
pub fn watch_folders_remove_rule(app: AppHandle, id: String) -> Result<(), String> {
    watch_folders::state(&app).remove_rule(&app, &id)
}

#[tauri::command]
pub fn watch_folders_scan_now(app: AppHandle, id: String) -> Result<(), String> {
    watch_folders::state(&app).scan_rule_now(&id)
}

#[tauri::command]
pub fn watch_folders_open_folder(app: AppHandle, id: String) -> Result<(), String> {
    let status = watch_folders::state(&app).status();
    let entry = status
        .rules
        .into_iter()
        .find(|r| r.rule.id == id)
        .ok_or_else(|| "Folder rule not found.".to_string())?;
    let raw = Path::new(&entry.rule.path);
    if !raw.is_dir() {
        return Err("This folder could not be found on disk.".to_string());
    }
    let canon = dunce::canonicalize(raw).map_err(|e| e.to_string())?;
    if !canon.is_dir() {
        return Err("This folder could not be found on disk.".to_string());
    }
    app.opener()
        .open_path(canon.to_string_lossy(), None::<&str>)
        .map_err(|e| e.to_string())
}
