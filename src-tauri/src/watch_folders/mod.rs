// ==============================================================================
// OWNERSHIP:
//   Continuous auto-convert folders ("Watch Folders", GitHub Issue #17):
//   - Manages per-folder rules persisted in `settings::Settings::watch_folders`.
//   - Coordinates dedicated directory watchers (`settle.rs`), Explorer visual
//     folder badges (`badge.rs`), idempotency stamps (`state.rs`), shared worker
//     slots + single-FFmpeg gate, and quiet per-folder notification coalescing.
// ==============================================================================
pub mod badge;
pub mod settle;
pub mod state;

use crate::core::app_error::AppError;
use crate::core::conversion::pipeline::convert;
use crate::core::conversion::registry::ConverterRegistry;
use crate::core::conversion::traits::ExecContext;
use crate::core::conversion::types::{large_input, AssetFamily, ConversionRequest, OutputFormat};
use crate::core::sniff::{canonical_ext, same_format, sniff_file};
use crate::i18n::{join_sentences, tr};
use crate::receipt::{Receipt, Tone};
use crate::rename_convert::{
    self, apply, folder_summary, needs_ffmpeg, queue, watch, FolderCounts, RenameConvert, Slots,
};
use crate::settings::WatchFolderRule;
use settle::{RawWatchMsg, SettledFile};
use state::{
    file_index_id, is_self_produced, record_self_produced, stamp_from_open_file, SourceStamp,
    StampKind, WatchStateStore,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

const MAX_QUEUED_WATCH_JOBS: usize = 2_000;
const WORKER_IDLE: Duration = Duration::from_secs(30);
const BATCH_QUIET_GAP: Duration = Duration::from_millis(800);

static HAS_WATCHED_PATHS: AtomicBool = AtomicBool::new(false);
static WATCHED_PATH_KEYS: OnceLock<RwLock<Vec<String>>> = OnceLock::new();

fn norm_path_key(raw: &str) -> String {
    raw.trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_lowercase()
}

fn sync_watched_path_index(rules: &[WatchFolderRule]) {
    let keys: Vec<String> = rules.iter().map(|r| norm_path_key(&r.path)).collect();
    HAS_WATCHED_PATHS.store(!keys.is_empty(), Ordering::Relaxed);
    let cell = WATCHED_PATH_KEYS.get_or_init(|| RwLock::new(Vec::new()));
    *cell.write().unwrap_or_else(|e| e.into_inner()) = keys;
}

/// Fast lock-free-when-empty check used by the drive rename watcher so plain
/// Explorer renames (`A` → `B`) or deletions (`A` → `$Recycle.Bin`) of an
/// already-watched folder reach `on_directory_renamed`.
pub fn is_watched_path(path: &Path) -> bool {
    if !HAS_WATCHED_PATHS.load(Ordering::Relaxed) {
        return false;
    }
    let Some(cell) = WATCHED_PATH_KEYS.get() else {
        return false;
    };
    let candidate = norm_path_key(&path.to_string_lossy());
    cell.read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|k| k == &candidate)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct WatchFolderRuleStatus {
    #[serde(flatten)]
    pub rule: WatchFolderRule,
    pub watching: bool,
    pub missing_paused: bool,
    pub active_jobs: usize,
    pub needs_ffmpeg: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct WatchFoldersStatus {
    pub enabled: bool,
    pub folder_badges: bool,
    pub rules: Vec<WatchFolderRuleStatus>,
}

#[derive(Default)]
struct LiveRule {
    generation: u64,
    watching_thread_gen: Option<u64>,
    cancel: Option<Arc<settle::WatcherCancel>>,
    watching: bool,
    missing_paused: bool,
    active_jobs: usize,
}

struct WatchBatch {
    folder_name: String,
    target: String,
    keep_original: bool,
    counts: FolderCounts,
    large: usize,
    single_pair: Option<(String, String)>,
    started_at: Instant,
    last_activity: Instant,
    flusher_running: bool,
}

struct WatchTask {
    rule: WatchFolderRule,
    path: PathBuf,
    stamp: SourceStamp,
    claim: rename_convert::Claim,
}

struct OutputClaim {
    reserved: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl Drop for OutputClaim {
    fn drop(&mut self) {
        self.reserved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

pub struct WatchFolders {
    registry: Arc<ConverterRegistry>,
    rename_convert: Arc<RenameConvert>,
    pub enabled: AtomicBool,
    pub folder_badges: AtomicBool,
    quitting: AtomicBool,
    data_dir: Mutex<Option<PathBuf>>,
    rules: Mutex<Vec<WatchFolderRule>>,
    live: Mutex<HashMap<String, LiveRule>>,
    store: Mutex<WatchStateStore>,
    batches: Mutex<HashMap<String, WatchBatch>>,
    reserved_outputs: Arc<Mutex<HashSet<String>>>,
    raw_tx: OnceLock<Sender<RawWatchMsg>>,
    ffmpeg_slots: Slots,
    queue: queue::WorkQueue<WatchTask>,
}

impl WatchFolders {
    pub fn new(registry: Arc<ConverterRegistry>, rename_convert: Arc<RenameConvert>) -> Arc<Self> {
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
        Arc::new(Self {
            registry,
            rename_convert,
            enabled: AtomicBool::new(true),
            folder_badges: AtomicBool::new(true),
            quitting: AtomicBool::new(false),
            data_dir: Mutex::new(None),
            rules: Mutex::new(Vec::new()),
            live: Mutex::new(HashMap::new()),
            store: Mutex::new(WatchStateStore::default()),
            batches: Mutex::new(HashMap::new()),
            reserved_outputs: Arc::new(Mutex::new(HashSet::new())),
            raw_tx: OnceLock::new(),
            ffmpeg_slots: Slots::new(1),
            queue: queue::WorkQueue::new(workers, MAX_QUEUED_WATCH_JOBS, WORKER_IDLE),
        })
    }

    /// Reserves a conflict-free output path across concurrent worker threads so
    /// same-stem inputs (`ab.jpg` + `ab.png`) never collide on `ab.webp`.
    fn reserve_output_path(
        &self,
        base_out: &Path,
        overwrite: bool,
        same_as_input: bool,
    ) -> (PathBuf, OutputClaim) {
        let mut reserved = self
            .reserved_outputs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let stem = base_out
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file");
        let ext = base_out.extension().and_then(|s| s.to_str()).unwrap_or("");

        let allow_existing_base = overwrite && !same_as_input;
        let base_key = norm_path_key(&base_out.to_string_lossy());
        if (allow_existing_base || !base_out.exists()) && !reserved.contains(&base_key) {
            reserved.insert(base_key.clone());
            return (
                base_out.to_path_buf(),
                OutputClaim {
                    reserved: Arc::clone(&self.reserved_outputs),
                    key: base_key,
                },
            );
        }

        for i in 2..10_000 {
            let candidate = base_out.with_file_name(format!("{stem} ({i}).{ext}"));
            let key = norm_path_key(&candidate.to_string_lossy());
            if !candidate.exists() && !reserved.contains(&key) {
                reserved.insert(key.clone());
                return (
                    candidate,
                    OutputClaim {
                        reserved: Arc::clone(&self.reserved_outputs),
                        key,
                    },
                );
            }
        }

        let fallback = apply::free_name(base_out);
        let key = norm_path_key(&fallback.to_string_lossy());
        reserved.insert(key.clone());
        (
            fallback,
            OutputClaim {
                reserved: Arc::clone(&self.reserved_outputs),
                key,
            },
        )
    }

    pub fn set_data_dir(&self, dir: PathBuf) {
        let state_path = dir.join("watch-state.json");
        let loaded = WatchStateStore::load(&state_path);
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) = loaded;
        *self.data_dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    }

    fn state_file_path(&self) -> Option<PathBuf> {
        self.data_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|d| d.join("watch-state.json"))
    }

    fn icon_dir_path(&self) -> Option<PathBuf> {
        self.data_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|d| d.join("folder-icons"))
    }

    pub fn start(self: &Arc<Self>, app: AppHandle) {
        let settings = crate::settings::load(&app);
        self.enabled
            .store(settings.auto_convert_folders, Ordering::Relaxed);
        self.folder_badges
            .store(settings.folder_badges, Ordering::Relaxed);
        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            *rules = settings.watch_folders;
            sync_watched_path_index(&rules);
            let valid_ids: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
            self.store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain_rules(&valid_ids);
        }

        let (tx, rx) = std::sync::mpsc::channel::<RawWatchMsg>();
        let _ = self.raw_tx.set(tx);

        let this_settled = Arc::clone(self);
        let app_settled = app.clone();
        let this_state = Arc::clone(self);
        let app_state = app.clone();

        settle::spawn_settle_coordinator(
            rx,
            move |settled| this_settled.on_file_settled(&app_settled, settled),
            move |rule_id, watching, replaced_or_deleted| {
                this_state.on_watch_state_changed(
                    &app_state,
                    &rule_id,
                    watching,
                    replaced_or_deleted,
                )
            },
        );

        self.reconcile_watchers_and_badges(Some(&app));
    }

    pub fn has_rules(&self) -> bool {
        !self
            .rules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    pub fn status(&self) -> WatchFoldersStatus {
        let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let list = rules
            .into_iter()
            .map(|rule| {
                let st = live.get(&rule.id);
                let needs_ff = self.target_may_need_ffmpeg(&rule.target_format);
                WatchFolderRuleStatus {
                    watching: st.is_some_and(|l| l.watching),
                    missing_paused: st.is_some_and(|l| l.missing_paused),
                    active_jobs: st.map_or(0, |l| l.active_jobs),
                    needs_ffmpeg: needs_ff,
                    rule,
                }
            })
            .collect();
        WatchFoldersStatus {
            enabled: self.enabled.load(Ordering::Relaxed),
            folder_badges: self.folder_badges.load(Ordering::Relaxed),
            rules: list,
        }
    }

    fn target_may_need_ffmpeg(&self, target: &str) -> bool {
        [AssetFamily::Video, AssetFamily::Audio]
            .iter()
            .any(|fam| self.registry.needs_ffmpeg(fam, target))
    }

    pub fn set_enabled(self: &Arc<Self>, app: &AppHandle, enabled: bool) -> Result<(), String> {
        self.enabled.store(enabled, Ordering::Relaxed);
        let res = crate::settings::save(app, |s| s.auto_convert_folders = enabled);
        self.reconcile_watchers_and_badges(Some(app));
        crate::tray::refresh(app);
        emit_changed(app);
        res
    }

    pub fn set_folder_badges(
        self: &Arc<Self>,
        app: &AppHandle,
        enabled: bool,
    ) -> Result<(), String> {
        self.folder_badges.store(enabled, Ordering::Relaxed);
        let res = crate::settings::save(app, |s| s.folder_badges = enabled);
        self.reconcile_watchers_and_badges(Some(app));
        emit_changed(app);
        res
    }

    /// Creates or updates a watch-folder rule. When `convert_existing` is
    /// `false` (Settings `+ Add folder`), pre-existing files in the folder are
    /// baselined so adding an existing folder never recycles old files by
    /// surprise. When `true` (Explorer `A.webp!`), existing compatible files
    /// are queued right away.
    pub fn upsert_rule(
        self: &Arc<Self>,
        app: &AppHandle,
        mut rule: WatchFolderRule,
        convert_existing: bool,
    ) -> Result<WatchFolderRule, String> {
        let canonical_dir = validate_watch_folder_path(Path::new(&rule.path))?;
        let target = canonical_ext(&rule.target_format.trim().to_ascii_lowercase());
        if !self.rename_convert.writable(&target) {
            return Err(format!("Unsupported output format: {}", rule.target_format));
        }
        rule.path = canonical_dir.to_string_lossy().into_owned();
        rule.target_format = target;
        rule.dir_id = file_index_id(&canonical_dir);

        let is_new;
        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let pos = rules.iter().position(|r| {
                (!rule.id.is_empty() && r.id == rule.id) || same_folder_path(&r.path, &rule.path)
            });
            match pos {
                Some(idx) => {
                    is_new = false;
                    rule.id = rules[idx].id.clone();
                    rules[idx] = rule.clone();
                }
                None => {
                    is_new = true;
                    if rule.id.is_empty() {
                        rule.id = uuid::Uuid::new_v4().simple().to_string();
                    }
                    rules.push(rule.clone());
                }
            }
            sync_watched_path_index(&rules);
            // Clear any missing_paused flag when the user explicitly saves/updates.
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            let entry = live.entry(rule.id.clone()).or_default();
            entry.missing_paused = false;
            entry.generation = entry.generation.wrapping_add(1);
            if let Some(prev_cancel) = entry.cancel.take() {
                prev_cancel.cancel();
            }
        }

        if is_new && !convert_existing {
            self.baseline_existing_files(&rule.id, &canonical_dir);
        }

        let snapshot = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let saved = crate::settings::save(app, |s| s.watch_folders = snapshot);
        self.reconcile_watchers_and_badges(Some(app));
        crate::tray::refresh(app);
        emit_changed(app);

        if convert_existing && rule.enabled && self.enabled.load(Ordering::Relaxed) {
            if let Some(tx) = self.raw_tx.get() {
                let _ = tx.send(RawWatchMsg::Rescan {
                    rule_id: rule.id.clone(),
                    folder: canonical_dir,
                });
            }
        }
        saved.map(|()| rule)
    }

    pub fn remove_rule(self: &Arc<Self>, app: &AppHandle, id: &str) -> Result<(), String> {
        let removed_path = {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let pos = rules.iter().position(|r| r.id == id);
            let out = pos.map(|idx| PathBuf::from(rules.remove(idx).path));
            sync_watched_path_index(&rules);
            out
        };
        if let Some(prev) = self
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id)
        {
            if let Some(cancel) = prev.cancel {
                cancel.cancel();
            }
        }
        if let Some(tx) = self.raw_tx.get() {
            let _ = tx.send(RawWatchMsg::DropRule {
                rule_id: id.to_string(),
            });
        }
        {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            if store.remove_rule(id) {
                if let Some(sf) = self.state_file_path() {
                    store.save(&sf);
                }
            }
        }
        if let Some(folder) = removed_path {
            let _ = badge::remove_desktop_ini(&folder);
        }
        let snapshot = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let saved = crate::settings::save(app, |s| s.watch_folders = snapshot);
        crate::tray::refresh(app);
        emit_changed(app);
        saved
    }

    /// Triggers an immediate scan of existing files inside `rule_id`.
    pub fn scan_rule_now(&self, rule_id: &str) -> Result<(), String> {
        let folder = {
            let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let r = rules
                .iter()
                .find(|r| r.id == rule_id)
                .ok_or_else(|| "Folder rule not found.".to_string())?;
            if !r.enabled || !self.enabled.load(Ordering::Relaxed) {
                return Err("Enable auto-convert on this folder first.".into());
            }
            PathBuf::from(&r.path)
        };
        {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.remove_rule(rule_id);
            if let Some(sf) = self.state_file_path() {
                store.save(&sf);
            }
        }
        if let Some(tx) = self.raw_tx.get() {
            let _ = tx.send(RawWatchMsg::Rescan {
                rule_id: rule_id.to_string(),
                folder,
            });
        }
        Ok(())
    }

    /// Updates a watched folder's stored path when the user renames it in
    /// Explorer (or pauses it if moved into `$Recycle.Bin` / skipped paths).
    pub fn on_directory_renamed(self: &Arc<Self>, app: &AppHandle, old: &Path, new: &Path) {
        let old_str = old.to_string_lossy();
        let new_str = new.to_string_lossy();
        let moved_to_trash = watch::skipped(&new_str);

        let mut changed = false;
        let mut paused_title: Option<String> = None;
        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            for rule in rules.iter_mut() {
                if same_folder_path(&rule.path, &old_str) {
                    changed = true;
                    let entry = live.entry(rule.id.clone()).or_default();
                    entry.generation = entry.generation.wrapping_add(1);
                    entry.watching_thread_gen = None;
                    if let Some(prev_cancel) = entry.cancel.take() {
                        prev_cancel.cancel();
                    }
                    if moved_to_trash {
                        rule.enabled = false;
                        entry.missing_paused = true;
                        entry.watching = false;
                        paused_title = Some(folder_display_name(old));
                    } else {
                        rule.path = new_str.clone().into_owned();
                        rule.dir_id = file_index_id(new);
                    }
                }
            }
            if changed {
                sync_watched_path_index(&rules);
            }
        }
        if !changed {
            return;
        }
        let snapshot = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let _ = crate::settings::save(app, |s| s.watch_folders = snapshot);
        self.reconcile_watchers_and_badges(Some(app));
        emit_changed(app);

        if let Some(name) = paused_title {
            crate::receipt::show(
                app,
                Receipt {
                    tone: Tone::Warning,
                    title: name,
                    body: tr("autoConvert.pausedDeleted", &[]),
                },
            );
        }
    }

    fn baseline_existing_files(&self, rule_id: &str, folder: &Path) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        for entry in entries.flatten().take(2_000) {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if settle::is_ignored_name(name) {
                continue;
            }
            if let Some(stamp) = quick_stamp(&path) {
                store.record(rule_id, name.to_lowercase(), stamp, StampKind::Converted);
            }
        }
        if let Some(sf) = self.state_file_path() {
            store.save(&sf);
        }
    }

    fn reconcile_watchers_and_badges(self: &Arc<Self>, _app: Option<&AppHandle>) {
        let global_on =
            self.enabled.load(Ordering::Relaxed) && !self.quitting.load(Ordering::Relaxed);
        let badges_on = self.folder_badges.load(Ordering::Relaxed);
        let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let icon_dir = self.icon_dir_path();
        let tip_prefix = tr("autoConvert.badgeTip", &[]);

        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let valid_ids: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
        live.retain(|id, st| {
            let keep = valid_ids.contains(id);
            if !keep {
                if let Some(cancel) = st.cancel.take() {
                    cancel.cancel();
                }
            }
            keep
        });

        for rule in &rules {
            let folder = PathBuf::from(&rule.path);
            let st = live.entry(rule.id.clone()).or_default();
            let should_watch = global_on && rule.enabled && !st.missing_paused;

            if let Some(ref icons) = icon_dir {
                let badge_fmt = (should_watch && badges_on).then_some(rule.target_format.as_str());
                badge::sync_folder_badge(&folder, icons, badge_fmt, &tip_prefix);
            }

            if !should_watch {
                st.watching = false;
                st.watching_thread_gen = None;
                st.generation = st.generation.wrapping_add(1);
                if let Some(cancel) = st.cancel.take() {
                    cancel.cancel();
                }
                continue;
            }

            if st.watching_thread_gen == Some(st.generation) {
                continue;
            }
            if let Some(prev_cancel) = st.cancel.take() {
                prev_cancel.cancel();
            }

            if let Some(tx) = self.raw_tx.get().cloned() {
                let gen = st.generation;
                st.watching_thread_gen = Some(gen);
                let this = Arc::clone(self);
                let rid = rule.id.clone();
                let rid_check = rule.id.clone();
                let dir_id = rule.dir_id;
                let cancel = settle::spawn_folder_watcher(rid, folder, dir_id, tx, move || {
                    if this.quitting.load(Ordering::Relaxed)
                        || !this.enabled.load(Ordering::Relaxed)
                    {
                        return false;
                    }
                    let mut live = this.live.lock().unwrap_or_else(|e| e.into_inner());
                    let keep = live
                        .get(&rid_check)
                        .is_some_and(|l| l.generation == gen && !l.missing_paused);
                    if !keep {
                        if let Some(l) = live.get_mut(&rid_check) {
                            if l.watching_thread_gen == Some(gen) {
                                l.watching_thread_gen = None;
                                l.watching = false;
                            }
                        }
                    }
                    keep
                });
                st.cancel = Some(cancel);
            }
        }
    }

    fn on_watch_state_changed(
        self: &Arc<Self>,
        app: &AppHandle,
        rule_id: &str,
        watching: bool,
        replaced_or_deleted: bool,
    ) {
        let mut auto_paused_name: Option<String> = None;
        {
            let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = live.get_mut(rule_id) {
                st.watching = watching;
                if replaced_or_deleted {
                    st.missing_paused = true;
                    st.watching_thread_gen = None;
                    st.generation = st.generation.wrapping_add(1);
                    if let Some(r) = rules.iter_mut().find(|r| r.id == rule_id) {
                        r.enabled = false;
                        auto_paused_name = Some(folder_display_name(Path::new(&r.path)));
                    }
                }
            }
        }
        if auto_paused_name.is_some() {
            let snapshot = self.rules.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let _ = crate::settings::save(app, |s| s.watch_folders = snapshot);
        }
        emit_changed(app);
        if let Some(name) = auto_paused_name {
            crate::receipt::show(
                app,
                Receipt {
                    tone: Tone::Warning,
                    title: name,
                    body: tr("autoConvert.pausedDeleted", &[]),
                },
            );
        }
    }

    fn on_file_settled(self: &Arc<Self>, app: &AppHandle, settled: SettledFile) {
        if self.quitting.load(Ordering::Relaxed) || !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some(rule) = ({
            let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            rules
                .iter()
                .find(|r| r.id == settled.rule_id && r.enabled)
                .cloned()
        }) else {
            return;
        };

        if is_self_produced(
            &settled.path,
            Some((settled.stamp.vol, settled.stamp.index)),
            settled.stamp.size,
        ) {
            return;
        }

        let Some(file_name) = settled.path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let file_key = file_name.to_lowercase();

        // Already processed this exact file stamp?
        let had_stamp = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            if store.matches(&rule.id, &file_key, settled.stamp) {
                return;
            }
            store
                .rules
                .get(&rule.id)
                .is_some_and(|m| m.contains_key(&file_key))
        };

        let content = match sniff_file(&settled.path) {
            Some(c) => c,
            None => {
                // Non-media files (`.txt`, `.zip`) are ignored silently. A file
                // whose extension claims a routable format for `rule.target_format`
                // but failed sniffing is damaged: record once and report in batch.
                let ext = settled
                    .path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| canonical_ext(&e.to_ascii_lowercase()))
                    .unwrap_or_default();
                if !ext.is_empty()
                    && !same_format(&ext, &rule.target_format)
                    && self.rename_convert.can_route(&ext, &rule.target_format)
                {
                    self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::Failed);
                    self.record_batch_event(app, &rule, |b| b.counts.failed += 1);
                }
                return;
            }
        };

        if same_format(content, &rule.target_format)
            || !self.rename_convert.can_route(content, &rule.target_format)
        {
            return;
        }

        // Stateless cold-start fallback: if watch-state.json had no entry for
        // this kept original and `<stem>.<target>` already sits next to it with
        // an equal-or-newer mtime, seed its stamp instead of making `(2)`.
        if !had_stamp && !rule.recycle_original && !rule.overwrite {
            let candidate = settled.path.with_extension(&rule.target_format);
            if let (Ok(in_m), Ok(out_m)) = (
                std::fs::metadata(&settled.path).and_then(|m| m.modified()),
                std::fs::metadata(&candidate).and_then(|m| m.modified()),
            ) {
                if out_m >= in_m {
                    self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::Converted);
                    return;
                }
            }
        }

        if !rule.allow_large && large_input(&settled.path).is_some() {
            self.record_stamp(&rule.id, file_key, settled.stamp, StampKind::SkippedLarge);
            self.record_batch_event(app, &rule, |b| b.large += 1);
            return;
        }

        let Some(claim) = self.rename_convert.claim(&settled.path) else {
            return;
        };

        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            live.entry(rule.id.clone()).or_default().active_jobs += 1;
        }
        emit_changed(app);

        let task = WatchTask {
            rule,
            path: settled.path,
            stamp: settled.stamp,
            claim,
        };
        let run: queue::Run<WatchTask> = {
            let (this, app) = (Arc::clone(self), app.clone());
            Arc::new(move |t| this.execute_watch_task(Some(&app), t))
        };
        if let Err(rejected) = self.queue.push(task, &run, &queue::spawn_thread) {
            self.decrement_active_job(&rejected.rule.id, Some(app));
        }
    }

    fn execute_watch_task(self: &Arc<Self>, app: Option<&AppHandle>, task: WatchTask) {
        let WatchTask {
            rule,
            path,
            stamp,
            claim,
        } = task;
        let _claim = claim;
        let file_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let file_key = file_name.to_lowercase();

        let stop =
            || self.quitting.load(Ordering::Relaxed) || !self.enabled.load(Ordering::Relaxed);
        let _slot = self.rename_convert.slots.take(stop);
        if stop() {
            self.decrement_active_job(&rule.id, app);
            return;
        }

        let res = self.convert_single(&rule, &path, &stop);
        match res {
            Ok((out_path, recycled)) => {
                if !rule.recycle_original || !recycled {
                    self.record_stamp(&rule.id, file_key, stamp, StampKind::Converted);
                }
                let out_name = out_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                if let Some(app) = app {
                    self.record_batch_event(app, &rule, |b| {
                        b.counts.done += 1;
                        if rule.recycle_original && !recycled {
                            b.counts.not_binned += 1;
                        }
                        if b.counts.done == 1 {
                            b.single_pair = Some((file_name, out_name));
                        } else {
                            b.single_pair = None;
                        }
                    });
                }
            }
            Err(AppError::Cancelled) => {}
            Err(ref e) if needs_ffmpeg(e) => {
                if let Some(app) = app {
                    self.record_batch_event(app, &rule, |b| b.counts.no_ffmpeg += 1);
                }
            }
            Err(AppError::Io(_)) => {
                // Transient I/O contention: report in batch without permanently
                // poisoning the stamp so a retry or rescan can still convert it.
                if let Some(app) = app {
                    self.record_batch_event(app, &rule, |b| b.counts.failed += 1);
                }
            }
            Err(_) => {
                self.record_stamp(&rule.id, file_key, stamp, StampKind::Failed);
                if let Some(app) = app {
                    self.record_batch_event(app, &rule, |b| b.counts.failed += 1);
                }
            }
        }
        self.decrement_active_job(&rule.id, app);
    }

    fn convert_single(
        &self,
        rule: &WatchFolderRule,
        input_path: &Path,
        stop: &dyn Fn() -> bool,
    ) -> Result<(PathBuf, bool), AppError> {
        let admitted_id = apply::capture_identity(input_path);
        let content = sniff_file(input_path)
            .ok_or_else(|| AppError::Validate("Input file is no longer readable".into()))?;
        let source = self.rename_convert.canonical(content);
        let family = self.registry.resolve_family(&source);
        let uses_ffmpeg = family == AssetFamily::Video
            || self.registry.needs_ffmpeg(&family, &rule.target_format);
        let _ff_slot = uses_ffmpeg.then(|| self.ffmpeg_slots.take(stop));
        if stop() {
            return Err(AppError::Cancelled);
        }

        let parent = input_path
            .parent()
            .ok_or_else(|| AppError::Validate("Input file has no parent folder".into()))?;
        let base_out = input_path.with_extension(&rule.target_format);
        let same_as_input = base_out
            .to_string_lossy()
            .eq_ignore_ascii_case(&input_path.to_string_lossy());
        let (mut final_path, mut _out_claim) =
            self.reserve_output_path(&base_out, rule.overwrite, same_as_input);
        let clobber = rule.overwrite
            && !same_as_input
            && final_path
                .to_string_lossy()
                .eq_ignore_ascii_case(&base_out.to_string_lossy());

        let mut opts = rule.options.clone();
        opts.entry("quality".to_string())
            .or_insert_with(|| 90.into());
        opts.insert("overwrite".into(), clobber.into());
        opts.insert("confirm_large".into(), true.into());

        let mut req = ConversionRequest {
            family: family.clone(),
            input_path: input_path.to_string_lossy().into_owned(),
            output_path: final_path.to_string_lossy().into_owned(),
            output_root: parent.to_string_lossy().into_owned(),
            output_format: OutputFormat(rule.target_format.clone()),
            options: serde_json::Value::Object(opts),
        };

        self.registry.validate(family, &req)?;

        let token = tokio_util::sync::CancellationToken::new();
        let ctx = ExecContext {
            token: Some(token),
            progress: None,
        };
        record_self_produced(&final_path, &final_path);
        let conv = match convert(&self.registry, &req, &ctx) {
            Err(AppError::Io(_)) if !clobber && final_path.exists() => {
                // External writer created `final_path` mid-conversion: pick the next free name.
                let (next_path, next_claim) =
                    self.reserve_output_path(&base_out, false, same_as_input);
                final_path = next_path;
                _out_claim = next_claim;
                req.output_path = final_path.to_string_lossy().into_owned();
                record_self_produced(&final_path, &final_path);
                convert(&self.registry, &req, &ctx)?
            }
            other => other?,
        };
        if !conv.success {
            return Err(AppError::Execute(conv.message));
        }
        record_self_produced(&final_path, &final_path);

        let mut recycled = false;
        if rule.recycle_original && !same_as_input && final_path.is_file() {
            recycled = recycle_source(input_path, || {
                admitted_id.is_none_or(|fid| apply::matches_identity(input_path, fid))
            });
        }
        #[cfg(not(test))]
        rename_convert::shell_notice::file_converted(
            input_path,
            &final_path,
            input_path,
            !recycled,
        );
        Ok((final_path, recycled))
    }

    fn record_stamp(&self, rule_id: &str, file_key: String, stamp: SourceStamp, kind: StampKind) {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        store.record(rule_id, file_key, stamp, kind);
        if let Some(sf) = self.state_file_path() {
            store.save(&sf);
        }
    }

    fn decrement_active_job(&self, rule_id: &str, app: Option<&AppHandle>) {
        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = live.get_mut(rule_id) {
                st.active_jobs = st.active_jobs.saturating_sub(1);
            }
        }
        if let Some(app) = app {
            emit_changed(app);
        }
    }

    fn record_batch_event(
        self: &Arc<Self>,
        app: &AppHandle,
        rule: &WatchFolderRule,
        update: impl FnOnce(&mut WatchBatch),
    ) {
        let spawn_flusher = {
            let mut batches = self.batches.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let batch = batches
                .entry(rule.id.clone())
                .or_insert_with(|| WatchBatch {
                    folder_name: folder_display_name(Path::new(&rule.path)),
                    target: rule.target_format.clone(),
                    keep_original: !rule.recycle_original,
                    counts: FolderCounts::default(),
                    large: 0,
                    single_pair: None,
                    started_at: now,
                    last_activity: now,
                    flusher_running: false,
                });
            batch.last_activity = now;
            batch.target = rule.target_format.clone();
            batch.keep_original = !rule.recycle_original;
            update(batch);
            if !batch.flusher_running {
                batch.flusher_running = true;
                true
            } else {
                false
            }
        };

        if spawn_flusher {
            let this = Arc::clone(self);
            let app = app.clone();
            let rid = rule.id.clone();
            let _ = std::thread::Builder::new()
                .name("zc-watch-card".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(250));
                    let active = this
                        .live
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&rid)
                        .map_or(0, |l| l.active_jobs);
                    if active > 0 {
                        continue;
                    }
                    let ready = {
                        let mut batches = this.batches.lock().unwrap_or_else(|e| e.into_inner());
                        let Some(b) = batches.get(&rid) else {
                            break;
                        };
                        if b.last_activity.elapsed() < BATCH_QUIET_GAP {
                            continue;
                        }
                        batches.remove(&rid)
                    };
                    if let Some(batch) = ready {
                        show_watch_batch_card(&app, batch);
                    }
                    break;
                });
        }
    }

    pub fn shut_down(&self, _max: Duration) {
        self.quitting.store(true, Ordering::SeqCst);
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        for st in live.values_mut() {
            st.watching = false;
            st.watching_thread_gen = None;
            st.generation = st.generation.wrapping_add(1);
            if let Some(cancel) = st.cancel.take() {
                cancel.cancel();
            }
        }
        drop(live);
        let _ = self.queue.drain();
    }

    pub fn resume(self: &Arc<Self>, app: Option<&AppHandle>) {
        self.quitting.store(false, Ordering::SeqCst);
        self.reconcile_watchers_and_badges(app);
    }
}

fn show_watch_batch_card(app: &AppHandle, b: WatchBatch) {
    let total_events = b.counts.done + b.counts.failed + b.counts.no_ffmpeg + b.large;
    if total_events == 0 {
        return;
    }
    let elapsed = b.started_at.elapsed();
    if b.counts.done == 1 && b.counts.failed == 0 && b.counts.no_ffmpeg == 0 && b.large == 0 {
        if let Some((from, to)) = b.single_pair {
            let bin = tr(
                if b.keep_original {
                    "rename.keptOriginal"
                } else if b.counts.not_binned == 0 {
                    "rename.inBin"
                } else {
                    "rename.notBinned"
                },
                &[],
            );
            let secs = elapsed.as_secs_f64();
            let time = if secs < 1.0 {
                format!("{:.0} ms", secs * 1000.0)
            } else {
                format!("{secs:.1} s")
            };
            let body = join_sentences(&[tr("rename.converted", &[("time", &time)]), bin]);
            crate::receipt::show(
                app,
                Receipt {
                    tone: Tone::Success,
                    title: format!("{} · {from} → {to}", b.folder_name),
                    body,
                },
            );
            return;
        }
    }
    let (tone, body) = folder_summary(&b.counts, b.large, 0, b.keep_original, elapsed);
    crate::receipt::show(
        app,
        Receipt {
            tone,
            title: format!("{} → {}", b.folder_name, b.target.to_uppercase()),
            body,
        },
    );
}

/// Sends `path` to the Recycle Bin, retrying briefly when Explorer's thumbnail
/// cache (`dllhost.exe`) or antivirus still holds a transient handle. Re-verifies
/// `still_same` before every attempt so a replacement file is never binned.
fn recycle_source(path: &Path, still_same: impl Fn() -> bool) -> bool {
    #[cfg(not(test))]
    {
        for attempt in 0..6 {
            if !still_same() {
                return false;
            }
            if trash::delete(path).is_ok() {
                return true;
            }
            if !path.exists() {
                return true;
            }
            if attempt < 5 {
                std::thread::sleep(Duration::from_millis(120));
            }
        }
        false
    }
    #[cfg(test)]
    {
        still_same() && std::fs::remove_file(path).is_ok()
    }
}

fn quick_stamp(path: &Path) -> Option<SourceStamp> {
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let (vol, index) = file_index_id(path).unwrap_or((0, 0));
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64);
    stamp_from_open_file(&mut file, vol, index, meta.len(), mtime)
}

pub fn validate_watch_folder_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("Choose an existing folder.".into());
    }
    let canon = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if canon.parent().is_none() || canon.file_name().is_none_or(|n| n.is_empty()) {
        return Err("A whole drive cannot be set as an auto-convert folder.".into());
    }
    let lower =
        format!("{}\\", canon.to_string_lossy().trim_end_matches('\\')).to_ascii_lowercase();
    const FORBIDDEN_TREES: &[&str] = &[
        "\\windows\\",
        "\\program files",
        "\\programdata\\",
        "\\$recycle.bin\\",
        "\\system volume information\\",
        "\\.git\\",
        "\\node_modules\\",
    ];
    if FORBIDDEN_TREES.iter().any(|s| lower.contains(s)) {
        return Err("System and repository folders cannot be auto-converted.".into());
    }
    for root in watch::user_folders()
        .into_iter()
        .chain(watch::desktop_folders())
    {
        let r_canon = dunce::canonicalize(&root).unwrap_or(root);
        if same_folder_path(&canon.to_string_lossy(), &r_canon.to_string_lossy()) {
            return Err(
                "Create or pick a subfolder rather than converting your entire Desktop, Downloads or Documents folder."
                    .into(),
            );
        }
    }
    Ok(canon)
}

pub fn same_folder_path(a: &str, b: &str) -> bool {
    let na = a.trim_end_matches(['\\', '/']).replace('/', "\\");
    let nb = b.trim_end_matches(['\\', '/']).replace('/', "\\");
    na.eq_ignore_ascii_case(&nb)
}

fn folder_display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn emit_changed(app: &AppHandle) {
    #[cfg(not(test))]
    {
        use tauri::Emitter;
        let _ = app.emit_to("main", "watch-folders://changed", ());
    }
    #[cfg(test)]
    let _ = app;
}

pub fn state(app: &AppHandle) -> Arc<WatchFolders> {
    app.state::<Arc<WatchFolders>>().inner().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_harness() -> (Arc<WatchFolders>, tempfile::TempDir) {
        let registry = Arc::new(ConverterRegistry::standard());
        let rc = RenameConvert::new(Arc::clone(&registry));
        let wf = WatchFolders::new(registry, rc);
        let data_dir = tempfile::tempdir().unwrap();
        wf.set_data_dir(data_dir.path().to_path_buf());
        (wf, data_dir)
    }

    fn write_tiny_png(path: &Path, color: [u8; 4]) {
        let mut img = image::RgbaImage::new(8, 8);
        for px in img.pixels_mut() {
            *px = image::Rgba(color);
        }
        img.save_with_format(path, image::ImageFormat::Png).unwrap();
    }

    #[test]
    fn guardrails_reject_drive_roots_system_dirs_and_bare_known_folders() {
        #[cfg(windows)]
        {
            assert!(validate_watch_folder_path(Path::new(r"C:\")).is_err());
            assert!(validate_watch_folder_path(Path::new(r"C:\Windows")).is_err());
            for known in watch::user_folders() {
                if known.is_dir() {
                    assert!(
                        validate_watch_folder_path(&known).is_err(),
                        "bare known folder {:?} must be rejected",
                        known
                    );
                }
            }
        }
        let sub = tempfile::tempdir().unwrap();
        let nested = sub.path().join("MyDropFolder");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(validate_watch_folder_path(&nested).is_ok());
    }

    #[test]
    fn converts_settled_png_keeps_or_recycles_original_and_stays_idempotent() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Exports");
        std::fs::create_dir_all(&folder).unwrap();

        let rule = WatchFolderRule {
            id: "r1".into(),
            enabled: true,
            path: folder.to_string_lossy().into_owned(),
            dir_id: file_index_id(&folder),
            target_format: "webp".into(),
            recycle_original: false,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        };
        wf.rules.lock().unwrap().push(rule.clone());

        // 1. Keep original = true: converts photo.png -> photo.webp and stamps it.
        let png = folder.join("photo.png");
        write_tiny_png(&png, [220, 40, 80, 255]);
        let stamp1 = quick_stamp(&png).unwrap();
        let claim1 = wf.rename_convert.claim(&png).unwrap();
        wf.execute_watch_task(
            None,
            WatchTask {
                rule: rule.clone(),
                path: png.clone(),
                stamp: stamp1,
                claim: claim1,
            },
        );
        let webp = folder.join("photo.webp");
        assert!(webp.is_file(), "webp output must be created");
        assert!(
            png.is_file(),
            "original must stay when recycle_original=false"
        );
        assert!(
            wf.store.lock().unwrap().matches("r1", "photo.png", stamp1),
            "stamp recorded so restarts do not re-convert"
        );

        // 2. Editing photo.png changes its bytes -> new stamp -> does NOT match old stamp!
        write_tiny_png(&png, [20, 180, 240, 255]);
        let stamp2 = quick_stamp(&png).unwrap();
        assert!(!wf.store.lock().unwrap().matches("r1", "photo.png", stamp2));

        // 3. Recycle original = true + overwrite = false -> creates photo (2).webp and removes png
        let mut recycle_rule = rule;
        recycle_rule.recycle_original = true;
        let claim2 = wf.rename_convert.claim(&png).unwrap();
        wf.execute_watch_task(
            None,
            WatchTask {
                rule: recycle_rule,
                path: png.clone(),
                stamp: stamp2,
                claim: claim2,
            },
        );
        assert!(folder.join("photo (2).webp").is_file());
        assert!(
            !png.exists(),
            "original disposed when recycle_original=true"
        );
    }

    #[test]
    fn concurrent_same_stem_inputs_convert_without_output_collision() {
        let (wf, _data) = test_harness();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Batch");
        std::fs::create_dir_all(&folder).unwrap();

        let rule = WatchFolderRule {
            id: "r-same-stem".into(),
            enabled: true,
            path: folder.to_string_lossy().into_owned(),
            dir_id: file_index_id(&folder),
            target_format: "webp".into(),
            recycle_original: true,
            overwrite: false,
            allow_large: false,
            options: serde_json::Map::new(),
        };
        wf.rules.lock().unwrap().push(rule.clone());

        let png = folder.join("ab.png");
        let jpg = folder.join("ab.jpg");
        write_tiny_png(&png, [200, 30, 60, 255]);
        image::RgbImage::from_pixel(8, 8, image::Rgb([30, 140, 220]))
            .save_with_format(&jpg, image::ImageFormat::Jpeg)
            .unwrap();

        let s_png = quick_stamp(&png).unwrap();
        let s_jpg = quick_stamp(&jpg).unwrap();
        let c_png = wf.rename_convert.claim(&png).unwrap();
        let c_jpg = wf.rename_convert.claim(&jpg).unwrap();

        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let wf1 = Arc::clone(&wf);
            let r1 = rule.clone();
            let p1 = png.clone();
            let b1 = &barrier;
            scope.spawn(move || {
                b1.wait();
                wf1.execute_watch_task(
                    None,
                    WatchTask {
                        rule: r1,
                        path: p1,
                        stamp: s_png,
                        claim: c_png,
                    },
                );
            });

            let wf2 = Arc::clone(&wf);
            let r2 = rule.clone();
            let p2 = jpg.clone();
            let b2 = &barrier;
            scope.spawn(move || {
                b2.wait();
                wf2.execute_watch_task(
                    None,
                    WatchTask {
                        rule: r2,
                        path: p2,
                        stamp: s_jpg,
                        claim: c_jpg,
                    },
                );
            });
        });

        assert!(
            folder.join("ab.webp").is_file(),
            "first output ab.webp must exist"
        );
        assert!(
            folder.join("ab (2).webp").is_file(),
            "second same-stem output ab (2).webp must exist without collision"
        );
        assert!(!png.exists(), "ab.png must be recycled");
        assert!(!jpg.exists(), "ab.jpg must be recycled");
    }
}
