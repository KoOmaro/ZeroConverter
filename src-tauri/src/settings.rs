// ==============================================================================
// OWNERSHIP:
//   The few settings the Rust side needs before any window exists
//   (the app can start hidden in the tray).
// ==============================================================================
use tauri::{AppHandle, Manager};

/// One continuous auto-convert folder rule.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WatchFolderRule {
    pub id: String,
    pub enabled: bool,
    pub path: String,
    /// NTFS `(volume_serial, dir_file_index)` captured when the rule was set,
    /// so deleting a folder and creating an unrelated one at the same path
    /// pauses the rule instead of converting files by surprise.
    pub dir_id: Option<(u32, u64)>,
    /// Canonical target format id (e.g. `"webp"`, `"png"`, `"mp3"`, `"mp4"`).
    pub target_format: String,
    /// Send the source file to the Recycle Bin once the output is verified.
    pub recycle_original: bool,
    /// Replace an existing output (`a.webp`) instead of naming `a (2).webp`.
    pub overwrite: bool,
    /// Convert inputs above 100 MB instead of skipping them.
    pub allow_large: bool,
    /// Per-folder encoder options (`quality`, `webp_mode`, `resize_mode`, ...).
    pub options: serde_json::Map<String, serde_json::Value>,
}

impl Default for WatchFolderRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            enabled: true,
            path: String::new(),
            dir_id: None,
            target_format: "webp".into(),
            recycle_original: false,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub rename_convert: bool,
    /// Folders the user added for rename-to-convert, on top of their own
    /// Desktop, Downloads, Documents, Pictures, Videos and Music.
    pub rename_folders: Vec<String>,
    /// Keep the original file by default on rename-to-convert (`&` reverses it).
    #[serde(default)]
    pub keep_original: bool,
    /// Master switch for continuous auto-convert folders.
    #[serde(default = "default_true")]
    pub auto_convert_folders: bool,
    /// Show the ZeroConverter badge on active auto-convert folders in Explorer.
    #[serde(default = "default_true")]
    pub folder_badges: bool,
    /// Configured continuous auto-convert folder rules.
    #[serde(default)]
    pub watch_folders: Vec<WatchFolderRule>,
    /// "Convert with ZeroConverter" in Explorer's right-click menu.
    pub context_menu: bool,
    /// The "still running in the tray" hint was shown once.
    pub tray_hint_shown: bool,
    /// Desktop notification cards.
    pub notify: bool,
    pub notify_sound: bool,
    pub notify_sound_id: String,
    pub notify_volume: u8,
    /// Look for a new version on GitHub once a day. Nothing is downloaded
    /// until the user says yes.
    pub auto_update: bool,
    /// The language the window runs in ("en", "tr"…), as the window last said;
    /// empty until it has. The tray and the right-click menu use it at start.
    pub language: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            rename_convert: true,
            rename_folders: Vec::new(),
            keep_original: false,
            auto_convert_folders: true,
            folder_badges: true,
            watch_folders: Vec::new(),
            context_menu: true,
            tray_hint_shown: false,
            notify: true,
            notify_sound: true,
            notify_sound_id: "silver".into(),
            notify_volume: 80,
            auto_update: true,
            language: String::new(),
        }
    }
}

fn path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|d| d.join("app-settings.json"))
}

/// Best-effort read for `--unregister-menu` (before a `tauri::AppHandle`
/// exists) so the uninstaller can clear Explorer folder badges.
pub fn load_for_uninstall() -> Settings {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return safe_defaults();
    };
    let p = std::path::PathBuf::from(appdata)
        .join("com.zerofoundry.zeroconverter")
        .join("app-settings.json");
    from_read(std::fs::read(p))
}

pub fn load(app: &AppHandle) -> Settings {
    match path(app) {
        Some(p) => from_read(std::fs::read(p)),
        None => from_read(Err(std::io::Error::other("no settings folder"))),
    }
}

/// No file yet: defaults. A file that cannot be read, or not as settings,
/// keeps rename-to-convert OFF, so a damaged or locked file never turns back
/// on a feature that changes the user's files.
fn from_read(read: std::io::Result<Vec<u8>>) -> Settings {
    match read {
        Ok(bytes) => parse(Some(&bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => parse(None),
        Err(_) => safe_defaults(),
    }
}

fn parse(bytes: Option<&[u8]>) -> Settings {
    match bytes {
        None => Settings::default(),
        Some(b) => serde_json::from_slice(b).unwrap_or_else(|_| safe_defaults()),
    }
}

/// Everything that acts on its own starts off: rename-to-convert, the
/// right-click menu and the update check. The user turns back on what they
/// want; a choice they made is never undone by a damaged file.
fn safe_defaults() -> Settings {
    Settings {
        rename_convert: false,
        auto_convert_folders: false,
        folder_badges: false,
        watch_folders: Vec::new(),
        context_menu: false,
        auto_update: false,
        ..Settings::default()
    }
}

/// Changes and writes the settings. The error says why the change will not
/// survive a restart, for the caller to show.
pub fn save(app: &AppHandle, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
    let p = path(app).ok_or("The settings folder could not be found.")?;
    save_at(&p, change)
}

/// Load, change and write the file at `p`, one writer at a time: two saves
/// at once (a tray click, a window command, the update check) each keep the
/// other's change. Today every caller runs on the main thread; the lock
/// keeps that from mattering.
fn save_at(p: &std::path::Path, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
    static SAVE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one_at_a_time = SAVE.lock().unwrap_or_else(|e| e.into_inner());
    let mut s = from_read(std::fs::read(p));
    change(&mut s);
    let write = || -> std::io::Result<()> {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        zero_fs::save_json_atomic(p, &s, zero_fs::SyncPolicy::Authoritative)
    };
    write().map_err(|e| format!("The setting could not be saved: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_uses_defaults() {
        let s = parse(None);
        assert!(s.rename_convert);
        assert!(!s.keep_original);
    }

    #[test]
    fn damaged_file_keeps_rename_convert_off() {
        let damaged = parse(Some(b"{ not json"));
        assert!(
            !damaged.rename_convert
                && !damaged.auto_convert_folders
                && !damaged.folder_badges
                && damaged.watch_folders.is_empty()
                && !damaged.context_menu
                && !damaged.auto_update
                && !damaged.keep_original
        );
        assert!(!parse(Some(br#"{"rename_convert": "yes"}"#)).rename_convert);
        assert!(!parse(Some(br#"{"auto_convert_folders": "yes"}"#)).auto_convert_folders);
    }

    #[test]
    fn an_unreadable_file_keeps_rename_convert_off() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let fallback = from_read(Err(denied));
        assert!(!fallback.rename_convert);
        assert!(!fallback.auto_convert_folders);
        assert!(fallback.watch_folders.is_empty());
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let fresh = from_read(Err(missing));
        assert!(fresh.rename_convert);
        assert!(fresh.auto_convert_folders);
    }

    #[test]
    fn saved_choice_is_kept() {
        assert!(!parse(Some(br#"{"rename_convert": false}"#)).rename_convert);
        assert!(parse(Some(br#"{"notify": false}"#)).rename_convert);
    }

    /// Two writers at once (a tray click while the window saves): each
    /// keeps the other's change. A loads first and writes last; without one
    /// lock across load, change and write, B's change is lost every time.
    #[test]
    fn concurrent_saves_keep_both_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app-settings.json");
        let (loaded, go) = std::sync::mpsc::channel::<()>();
        let a = {
            let file = file.clone();
            std::thread::spawn(move || {
                save_at(&file, |s| {
                    loaded.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    s.notify = false;
                })
            })
        };
        go.recv().unwrap();
        save_at(&file, |s| s.auto_update = false).unwrap();
        a.join().unwrap().unwrap();
        let saved = from_read(std::fs::read(&file));
        assert!(!saved.notify, "A's change is kept");
        assert!(!saved.auto_update, "B's change is kept");
    }

    #[test]
    fn old_settings_without_keep_original_default_to_false() {
        let s = parse(Some(br#"{"rename_convert": true, "notify": false}"#));
        assert!(!s.keep_original);
        assert!(s.rename_convert);
        assert!(!s.notify);
        assert!(s.auto_convert_folders);
        assert!(s.folder_badges);
        assert!(s.watch_folders.is_empty());
        assert!(parse(Some(br#"{"keep_original": true}"#)).keep_original);
    }
}
