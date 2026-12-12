// ==============================================================================
// OWNERSHIP:
//   Dedicated directory watcher + non-blocking two-stage settle coordinator for
//   continuous auto-convert folders:
//   - Never holds a handle on a watched folder or a folder above it (Windows
//     would refuse to rename, move or delete those): on a local fixed drive
//     one `ReadDirectoryChangesW` on the volume root, filtered to the folder;
//     on removable drives and network shares a light listing every few
//     seconds. Follows a moved folder by its file id.
//   - Rescans (with only directory metadata) when a watch starts, after an
//     overflow, and on request; big folders feed in batches, and nothing is
//     dropped while the conversion queue is full.
//   - Guards against cloud placeholder hydration (`FILE_FLAG_OPEN_NO_RECALL` +
//     `RECALL_ON_DATA_ACCESS | RECALL_ON_OPEN | OFFLINE`), Firefox/Blender
//     0-byte placeholders and `.part`/`.crdownload` companions, and half-written
//     copies (`share_mode(FILE_SHARE_READ)` without `FILE_SHARE_WRITE`).
// ==============================================================================
use super::state::{file_index_id, stamp_from_open_file, SourceStamp};
use crate::rename_convert::watch::{buffer_bytes, keep_watching, WatchEnd};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Sticky, race-free stop signal for a dedicated `ReadDirectoryChangesW` loop.
/// Backed on Windows by a manual-reset kernel event (`CreateEventW`) paired with
/// overlapped directory I/O (`WaitForMultipleObjects`), eliminating any window
/// where `CancelIoEx` could miss a not-yet-issued IRP.
pub struct WatcherCancel {
    cancelled: AtomicBool,
    #[cfg(windows)]
    stop_event: isize,
}

impl Default for WatcherCancel {
    fn default() -> Self {
        #[cfg(windows)]
        let stop_event = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                1, // bManualReset = TRUE (sticky once signaled)
                0,
                std::ptr::null(),
            ) as isize
        };
        Self {
            cancelled: AtomicBool::new(false),
            #[cfg(windows)]
            stop_event,
        }
    }
}

#[cfg(windows)]
impl Drop for WatcherCancel {
    fn drop(&mut self) {
        if self.stop_event != 0 {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.stop_event as _);
            }
        }
    }
}

impl WatcherCancel {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        if self.stop_event != 0 {
            unsafe {
                let _ = windows_sys::Win32::System::Threading::SetEvent(self.stop_event as _);
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Quiet window after the most recent filesystem event before Pass 1 probes.
const QUIET_DEBOUNCE: Duration = Duration::from_millis(300);
/// Confirmation gap between Pass 1 and Pass 2 (handle closed in between so
/// browser `:Zone.Identifier` ADS writes and Defender scans finish cleanly).
const CONFIRM_GAP: Duration = Duration::from_millis(200);
/// Maximum time a locked file with pre-allocated size (`CopyFileExW` over slow
/// USB/NAS) stays polled before giving up.
const MAX_STALL: Duration = Duration::from_secs(15 * 60);

/// Transient names that must never be probed or converted.
pub fn is_ignored_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.is_empty()
        || lower.starts_with('.')
        || lower.starts_with("~$")
        || lower.starts_with("zero_tmp_")
        || lower == "desktop.ini"
        || lower == "thumbs.db"
        || lower.contains(".tmp.")
        || lower.ends_with(".tmp")
        || lower.ends_with(".temp")
        || lower.ends_with(".part")
        || lower.ends_with(".partial")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".opdownload")
        || lower.ends_with(".download")
}

/// True when a browser download companion (`foo.png.part`, `foo.png.crdownload`)
/// sits next to `path`, meaning `path` is a 0-byte reservation placeholder.
fn has_active_download_companion(path: &Path) -> bool {
    let base = path.as_os_str().to_string_lossy();
    [".part", ".crdownload", ".opdownload", ".partial"]
        .iter()
        .any(|ext| Path::new(&format!("{base}{ext}")).exists())
}

#[derive(Debug)]
pub enum RawWatchMsg {
    SetRuleGen {
        rule_id: String,
        generation: u64,
    },
    Arrival {
        rule_id: String,
        generation: Option<u64>,
        path: PathBuf,
        cold_start: bool,
        delay: Option<Duration>,
    },
    Rescan {
        rule_id: String,
        generation: Option<u64>,
        folder: PathBuf,
        cold_start: bool,
    },
    WatchState {
        rule_id: String,
        generation: u64,
        watching: bool,
        replaced_or_deleted: bool,
    },
    /// The watched folder (or a folder above it) was renamed or moved: the
    /// same directory now lives at `to`.
    Moved {
        rule_id: String,
        generation: u64,
        from: PathBuf,
        to: PathBuf,
    },
    DropRule {
        rule_id: String,
    },
    Stop,
}

#[derive(Debug, Clone)]
pub struct SettledFile {
    pub rule_id: String,
    pub path: PathBuf,
    pub stamp: SourceStamp,
    pub cold_start: bool,
}

/// One entry of a directory listing, read from the directory itself: no
/// file is opened, so a cloud placeholder is never downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntryMeta {
    pub name: String,
    pub vol: u32,
    /// File index (0 when the file system does not give one).
    pub index: u64,
    pub size: u64,
    /// Last write time, in the same units as `SourceStamp::mtime`.
    pub mtime: u64,
    pub attrs: u32,
    pub is_dir: bool,
}

impl DirEntryMeta {
    pub(super) fn metadata_stamp(&self) -> SourceStamp {
        SourceStamp {
            vol: self.vol,
            index: self.index,
            size: self.size,
            mtime: self.mtime,
            sample_hash: 0,
        }
    }

    /// Hidden, system, or a cloud file not on this PC: never probed.
    pub fn skipped_by_probe(&self) -> bool {
        self.attrs & platform::NEVER_PROBED_ATTRS != 0
    }
}

/// Lists `folder` (files and folders, hidden ones too) from directory
/// metadata only.
pub fn list_dir(folder: &Path) -> std::io::Result<Vec<DirEntryMeta>> {
    platform::list_dir(folder)
}

/// What the settle coordinator asks of its owner.
pub trait SettleHost: Send + 'static {
    /// A file stopped changing and can be converted.
    fn settled(&self, file: SettledFile);
    fn watch_state(
        &self,
        rule_id: String,
        generation: u64,
        watching: bool,
        replaced_or_deleted: bool,
    );
    fn moved(&self, rule_id: String, generation: u64, from: PathBuf, to: PathBuf);
    /// Was this entry handled before (judged from directory metadata)?
    fn already_handled(&self, rule_id: &str, entry: &DirEntryMeta) -> bool;
    /// Can the conversion queue take more work now?
    fn has_room(&self) -> bool;
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PassMeta {
    vol: u32,
    index: u64,
    size: u64,
    mtime: u64,
}

enum ProbeOutcome {
    Drop,
    Locked {
        progress: (u64, u64),
    },
    Ready {
        meta: PassMeta,
        stamp: Option<SourceStamp>,
    },
}

struct PendingEntry {
    rule_id: String,
    path: PathBuf,
    cold_start: bool,
    next_check: Instant,
    backoff: Duration,
    last_progress: (u64, u64),
    stall_since: Instant,
    pass1: Option<PassMeta>,
}

/// Files a rescan found that still wait for a place in the settle list.
struct Backlog {
    cold_start: bool,
    paths: VecDeque<PathBuf>,
}

/// At most this many files of one rule wait in the settle list at once; a
/// rescan of a bigger folder feeds the rest in as these finish.
const RESCAN_BATCH: usize = 256;
/// How long a settled file waits while the conversion queue is full.
const QUEUE_FULL_WAIT: Duration = Duration::from_secs(1);
/// How often a waiting backlog checks for room.
const BACKLOG_TICK: Duration = Duration::from_millis(250);

/// The files of `folder` a rescan should look at: not folders, not
/// temporary or hidden names, and not handled before.
fn rescan_candidates(
    folder: &Path,
    already_handled: impl Fn(&DirEntryMeta) -> bool,
) -> VecDeque<PathBuf> {
    let Ok(entries) = list_dir(folder) else {
        return VecDeque::new();
    };
    entries
        .into_iter()
        .filter(|e| {
            !e.is_dir && !is_ignored_name(&e.name) && !e.skipped_by_probe() && !already_handled(e)
        })
        .map(|e| folder.join(&e.name))
        .collect()
}

/// Runs the single background settle coordinator thread (`zc-watch-settle`).
pub fn spawn_settle_coordinator(rx: mpsc::Receiver<RawWatchMsg>, host: impl SettleHost) {
    let _ = std::thread::Builder::new()
        .name("zc-watch-settle".into())
        .spawn(move || run_coordinator(&rx, &host));
}

fn run_coordinator(rx: &mpsc::Receiver<RawWatchMsg>, host: &impl SettleHost) {
    let mut pending: HashMap<(String, String), PendingEntry> = HashMap::new();
    let mut backlogs: HashMap<String, Backlog> = HashMap::new();
    let mut active_gen: HashMap<String, u64> = HashMap::new();
    loop {
        let now = Instant::now();
        let mut next_wake = pending.values().map(|p| p.next_check).min();
        if !backlogs.is_empty() {
            let tick = now + BACKLOG_TICK;
            next_wake = Some(next_wake.map_or(tick, |w| w.min(tick)));
        }
        let msg = match next_wake {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(now);
                match rx.recv_timeout(wait) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
        };

        let stale = |active_gen: &HashMap<String, u64>, rule_id: &str, gen: Option<u64>| {
            gen.is_some_and(|g| active_gen.get(rule_id).is_some_and(|&a| a != g))
        };
        if let Some(m) = msg {
            match m {
                RawWatchMsg::Stop => break,
                RawWatchMsg::SetRuleGen {
                    rule_id,
                    generation,
                } => {
                    active_gen.insert(rule_id, generation);
                }
                RawWatchMsg::DropRule { rule_id } => {
                    active_gen.remove(&rule_id);
                    pending.retain(|(rid, _), _| rid != &rule_id);
                    backlogs.remove(&rule_id);
                }
                RawWatchMsg::WatchState {
                    rule_id,
                    generation,
                    watching,
                    replaced_or_deleted,
                } => {
                    if stale(&active_gen, &rule_id, Some(generation)) {
                        continue;
                    }
                    if !watching {
                        pending.retain(|(rid, _), _| rid != &rule_id);
                        backlogs.remove(&rule_id);
                    }
                    host.watch_state(rule_id, generation, watching, replaced_or_deleted);
                }
                RawWatchMsg::Moved {
                    rule_id,
                    generation,
                    from,
                    to,
                } => {
                    if stale(&active_gen, &rule_id, Some(generation)) {
                        continue;
                    }
                    pending.retain(|(rid, _), _| rid != &rule_id);
                    backlogs.remove(&rule_id);
                    host.moved(rule_id, generation, from, to);
                }
                RawWatchMsg::Arrival {
                    rule_id,
                    generation,
                    path,
                    cold_start,
                    delay,
                } => {
                    if stale(&active_gen, &rule_id, generation) {
                        continue;
                    }
                    queue_arrival(
                        &mut pending,
                        rule_id,
                        path,
                        Instant::now(),
                        cold_start,
                        delay.unwrap_or(QUIET_DEBOUNCE),
                    );
                }
                RawWatchMsg::Rescan {
                    rule_id,
                    generation,
                    folder,
                    cold_start,
                } => {
                    if stale(&active_gen, &rule_id, generation) {
                        continue;
                    }
                    let paths = rescan_candidates(&folder, |e| host.already_handled(&rule_id, e));
                    // A newer listing replaces an older one; a cold scan
                    // (the user's "convert existing files") stays cold.
                    let was_cold = backlogs.get(&rule_id).is_some_and(|b| b.cold_start);
                    if paths.is_empty() {
                        backlogs.remove(&rule_id);
                    } else {
                        backlogs.insert(
                            rule_id,
                            Backlog {
                                cold_start: cold_start || was_cold,
                                paths,
                            },
                        );
                    }
                }
            }
        }

        refill_from_backlogs(&mut pending, &mut backlogs, host.has_room());

        // Process all due pending entries
        let now = Instant::now();
        let due_keys: Vec<(String, String)> = pending
            .iter()
            .filter(|(_, e)| e.next_check <= now)
            .map(|(k, _)| k.clone())
            .collect();

        for key in due_keys {
            let Some(mut entry) = pending.remove(&key) else {
                continue;
            };
            if !host.has_room() {
                // The conversion queue is full: wait without probing, and
                // look again from scratch once there is room.
                entry.pass1 = None;
                entry.next_check = now + QUEUE_FULL_WAIT;
                pending.insert(key, entry);
                continue;
            }
            let need_stamp = entry.pass1.is_some();
            match probe_candidate(&entry.path, need_stamp) {
                ProbeOutcome::Drop => {}
                ProbeOutcome::Locked { progress } => {
                    entry.pass1 = None;
                    if progress != entry.last_progress && progress != (0, 0) {
                        entry.last_progress = progress;
                        entry.stall_since = now;
                        entry.backoff = Duration::from_millis(500);
                    } else if now.saturating_duration_since(entry.stall_since) >= MAX_STALL {
                        continue;
                    } else {
                        entry.backoff = (entry.backoff * 2).min(Duration::from_secs(2));
                    }
                    entry.next_check = now + entry.backoff;
                    pending.insert(key, entry);
                }
                ProbeOutcome::Ready { meta, stamp } => match entry.pass1 {
                    None => {
                        entry.pass1 = Some(meta);
                        entry.next_check = now + CONFIRM_GAP;
                        pending.insert(key, entry);
                    }
                    Some(prev) if prev == meta => {
                        if let Some(stamp) = stamp {
                            host.settled(SettledFile {
                                rule_id: entry.rule_id,
                                path: entry.path,
                                stamp,
                                cold_start: entry.cold_start,
                            });
                        }
                    }
                    Some(_) => {
                        // Changed between Pass 1 and Pass 2: confirm once more.
                        entry.pass1 = Some(meta);
                        entry.next_check = now + CONFIRM_GAP;
                        pending.insert(key, entry);
                    }
                },
            }
        }
    }
}

/// Moves rescanned files into the settle list, at most [`RESCAN_BATCH`] of
/// one rule at a time, and only while the conversion queue has room.
fn refill_from_backlogs(
    pending: &mut HashMap<(String, String), PendingEntry>,
    backlogs: &mut HashMap<String, Backlog>,
    has_room: bool,
) {
    if !has_room || backlogs.is_empty() {
        return;
    }
    let now = Instant::now();
    for (rule_id, backlog) in backlogs.iter_mut() {
        let waiting = pending.keys().filter(|(rid, _)| rid == rule_id).count();
        for _ in waiting..RESCAN_BATCH {
            let Some(path) = backlog.paths.pop_front() else {
                break;
            };
            queue_rescanned(pending, rule_id, path, now, backlog.cold_start);
        }
    }
    backlogs.retain(|_, b| !b.paths.is_empty());
}

fn pending_key(rule_id: &str, path: &Path) -> Option<(String, String)> {
    let name = path.file_name().and_then(|n| n.to_str())?;
    (!is_ignored_name(name)).then(|| (rule_id.to_string(), name.to_lowercase()))
}

/// A file found by a rescan. One already waiting keeps its timing; a cold
/// scan keeps it cold.
fn queue_rescanned(
    pending: &mut HashMap<(String, String), PendingEntry>,
    rule_id: &str,
    path: PathBuf,
    now: Instant,
    cold_start: bool,
) {
    let Some(key) = pending_key(rule_id, &path) else {
        return;
    };
    match pending.get_mut(&key) {
        Some(existing) => existing.cold_start |= cold_start,
        None => {
            pending.insert(
                key,
                new_pending(rule_id.to_string(), path, now, cold_start, QUIET_DEBOUNCE),
            );
        }
    }
}

fn new_pending(
    rule_id: String,
    path: PathBuf,
    now: Instant,
    cold_start: bool,
    initial_delay: Duration,
) -> PendingEntry {
    PendingEntry {
        rule_id,
        path,
        cold_start,
        next_check: now + initial_delay,
        backoff: Duration::from_millis(150),
        last_progress: (0, 0),
        stall_since: now,
        pass1: None,
    }
}

fn queue_arrival(
    pending: &mut HashMap<(String, String), PendingEntry>,
    rule_id: String,
    path: PathBuf,
    now: Instant,
    cold_start: bool,
    initial_delay: Duration,
) {
    let Some(key) = pending_key(&rule_id, &path) else {
        return;
    };
    match pending.get_mut(&key) {
        Some(existing) => {
            existing.path = path;
            existing.cold_start &= cold_start;
            existing.pass1 = None;
            existing.stall_since = now;
            existing.next_check = now + initial_delay;
        }
        None => {
            pending.insert(
                key,
                new_pending(rule_id, path, now, cold_start, initial_delay),
            );
        }
    }
}

/// Probes `path` without hydrating cloud placeholders and without tolerating
/// active writers (`share_mode(FILE_SHARE_READ)` only).
fn probe_candidate(path: &Path, compute_stamp: bool) -> ProbeOutcome {
    if has_active_download_companion(path) {
        return ProbeOutcome::Drop;
    }
    platform::probe_file(path, compute_stamp)
}

/// Where a watched folder is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderStatus {
    Present,
    /// Its drive or share is not there (a USB stick that is out, a share
    /// that is down): wait for it.
    Offline,
    /// The same directory now lives elsewhere (it, or a folder above it, was
    /// renamed or moved).
    Moved(PathBuf),
    /// Deleted, or another folder took its place.
    Gone,
}

/// Finds out where `folder` is, following it by identity when its path no
/// longer leads to it.
pub fn folder_status(folder: &Path, expected_dir_id: Option<(u32, u64)>) -> FolderStatus {
    let known_id = expected_dir_id.filter(|&(v, i)| v != 0 && i != 0);
    if folder.is_dir() {
        let replaced = known_id.is_some_and(|exp| {
            file_index_id(folder).is_some_and(|cur| cur.0 != 0 && cur.1 != 0 && cur != exp)
        });
        if !replaced {
            return FolderStatus::Present;
        }
    } else {
        // Distinguish an unplugged drive (`E:\` gone) from a deleted folder
        // on a drive that is there (`C:\Users\me\Desktop` still exists).
        let drive_online = folder
            .ancestors()
            .skip(1)
            .any(|anc| !anc.as_os_str().is_empty() && anc.is_dir());
        if !drive_online {
            return FolderStatus::Offline;
        }
    }
    match known_id.and_then(|id| platform::locate_dir_by_id(folder, id)) {
        Some(now_at)
            if !super::same_folder_path(&now_at.to_string_lossy(), &folder.to_string_lossy()) =>
        {
            FolderStatus::Moved(now_at)
        }
        _ => FolderStatus::Gone,
    }
}

/// Spawns a dedicated resilient directory watcher thread for one rule.
///
/// No handle is ever held on the watched folder or on a folder above it
/// (Windows would then refuse to rename, move or delete those): on a local
/// fixed drive the watch is placed on the drive's root and filtered to the
/// folder; on removable drives and network shares the folder is listed
/// every few seconds instead, so nothing stops a USB stick from being
/// ejected safely.
pub fn spawn_folder_watcher(
    rule_id: String,
    generation: u64,
    folder: PathBuf,
    expected_dir_id: Option<(u32, u64)>,
    tx: Sender<RawWatchMsg>,
    still_wanted: impl Fn() -> bool + Send + 'static,
) -> Arc<WatcherCancel> {
    let cancel = Arc::new(WatcherCancel::default());
    let cancel_thread = Arc::clone(&cancel);
    let _ = std::thread::Builder::new()
        .name("zc-watch-dir".into())
        .spawn(move || {
            let wanted = || !cancel_thread.is_cancelled() && still_wanted();
            let ctx = WatchCtx {
                rule_id: &rule_id,
                generation,
                folder: &folder,
                expected_dir_id,
                tx: &tx,
                wanted: &wanted,
                cancel: &cancel_thread,
            };
            keep_watching(
                || {
                    if !wanted() {
                        return WatchEnd::Dropped;
                    }
                    match folder_status(&folder, expected_dir_id) {
                        FolderStatus::Present => {}
                        FolderStatus::Offline => return WatchEnd::CouldNotOpen,
                        other => {
                            ctx.report_gone(other);
                            return WatchEnd::Dropped;
                        }
                    }
                    let end = platform::watch_folder(&ctx);
                    if end != WatchEnd::Dropped && wanted() {
                        let _ = tx.send(RawWatchMsg::WatchState {
                            rule_id: rule_id.clone(),
                            generation,
                            watching: false,
                            replaced_or_deleted: false,
                        });
                    }
                    end
                },
                wanted,
                std::thread::sleep,
            );
        });
    cancel
}

/// What one watch thread works with.
struct WatchCtx<'a> {
    rule_id: &'a str,
    generation: u64,
    folder: &'a Path,
    expected_dir_id: Option<(u32, u64)>,
    tx: &'a Sender<RawWatchMsg>,
    wanted: &'a dyn Fn() -> bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    cancel: &'a WatcherCancel,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl WatchCtx<'_> {
    /// The folder is listened to: say so, and look for files that arrived
    /// while it was not (the app was closed, the drive was out, the rule was
    /// paused, a burst overflowed the watch).
    fn started(&self) {
        let _ = self.tx.send(RawWatchMsg::WatchState {
            rule_id: self.rule_id.to_string(),
            generation: self.generation,
            watching: true,
            replaced_or_deleted: false,
        });
        self.rescan();
    }

    fn rescan(&self) {
        let _ = self.tx.send(RawWatchMsg::Rescan {
            rule_id: self.rule_id.to_string(),
            generation: Some(self.generation),
            folder: self.folder.to_path_buf(),
            cold_start: false,
        });
    }

    fn arrival(&self, name: &str) {
        if is_ignored_name(name) {
            return;
        }
        let _ = self.tx.send(RawWatchMsg::Arrival {
            rule_id: self.rule_id.to_string(),
            generation: Some(self.generation),
            path: self.folder.join(name),
            cold_start: false,
            delay: None,
        });
    }

    /// Reports a folder that moved or is gone. Returns `true` when the watch
    /// must end.
    fn report_gone(&self, status: FolderStatus) -> bool {
        if !(self.wanted)() {
            return true;
        }
        match status {
            FolderStatus::Present | FolderStatus::Offline => false,
            FolderStatus::Moved(to) => {
                let _ = self.tx.send(RawWatchMsg::Moved {
                    rule_id: self.rule_id.to_string(),
                    generation: self.generation,
                    from: self.folder.to_path_buf(),
                    to,
                });
                true
            }
            FolderStatus::Gone => {
                let _ = self.tx.send(RawWatchMsg::WatchState {
                    rule_id: self.rule_id.to_string(),
                    generation: self.generation,
                    watching: false,
                    replaced_or_deleted: true,
                });
                true
            }
        }
    }

    /// Checks the folder after a change that may have moved it.
    fn check_folder(&self) -> Option<WatchEnd> {
        let status = folder_status(self.folder, self.expected_dir_id);
        if status == FolderStatus::Offline {
            return Some(WatchEnd::Stopped);
        }
        self.report_gone(status).then_some(WatchEnd::Dropped)
    }
}

/// Seconds between two listings of a polled folder: longer for big ones.
#[cfg_attr(not(windows), allow(dead_code))]
fn poll_interval(entries: usize) -> Duration {
    Duration::from_secs((2 + entries as u64 / 1_000).min(30))
}

/// Entries of a polled folder that are new or changed since `before`.
#[cfg_attr(not(windows), allow(dead_code))]
fn poll_changes<'a>(
    before: &HashMap<String, (SourceStamp, u32)>,
    now: &'a [DirEntryMeta],
) -> Vec<&'a DirEntryMeta> {
    now.iter()
        .filter(|e| !e.is_dir)
        .filter(|e| {
            before
                .get(&e.name.to_lowercase())
                .is_none_or(|(stamp, attrs)| {
                    *attrs != e.attrs || !stamp.same_metadata(&e.metadata_stamp())
                })
        })
        .collect()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn poll_snapshot(entries: &[DirEntryMeta]) -> HashMap<String, (SourceStamp, u32)> {
    entries
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| (e.name.to_lowercase(), (e.metadata_stamp(), e.attrs)))
        .collect()
}

/// The file name in `full_rel` (a change-notice path, relative to the volume
/// root) when the file lies directly in the folder `rel` (lower case), spelled
/// as Windows sent it. Only the parent is compared in lower case: lower-casing
/// can change a name's length (`İ` grows by a byte), so the name is never cut
/// out of the original by the lower-case length.
#[cfg_attr(not(windows), allow(dead_code))]
fn name_in_folder<'a>(full_rel: &'a str, rel: &str) -> Option<&'a str> {
    let (parent, name) = full_rel.rsplit_once('\\')?;
    (!name.is_empty() && parent.to_lowercase() == rel).then_some(name)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_IO_PENDING, ERROR_NO_MORE_FILES, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, FileIdType,
        GetDriveTypeW, GetFileInformationByHandle, GetFileInformationByHandleEx,
        GetFinalPathNameByHandleW, GetVolumePathNameW, OpenFileById, ReadDirectoryChangesW,
        BY_HANDLE_FILE_INFORMATION, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
        FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_SYSTEM,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OVERLAPPED,
        FILE_ID_BOTH_DIR_INFO, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_LIST_DIRECTORY,
        FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
        FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, ResetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    const CLOUD_DEHYDRATED_MASK: u32 = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    /// Hidden, system, or a cloud file not on this PC: never probed.
    pub const NEVER_PROBED_ATTRS: u32 =
        FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | CLOUD_DEHYDRATED_MASK;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn probe_file(path: &Path, compute_stamp: bool) -> ProbeOutcome {
        let Ok(sym) = std::fs::symlink_metadata(path) else {
            return ProbeOutcome::Drop;
        };
        if sym.file_type().is_symlink() || sym.is_dir() {
            return ProbeOutcome::Drop;
        }
        let attrs = sym.file_attributes();
        if attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | CLOUD_DEHYDRATED_MASK) != 0 {
            return ProbeOutcome::Drop;
        }
        let size_hint = sym.len();
        let mtime_hint = sym.last_write_time();
        if size_hint == 0 {
            // Never open or hold a handle on a 0-byte placeholder (Firefox / Blender).
            return ProbeOutcome::Drop;
        }

        let opened = std::fs::OpenOptions::new()
            .read(true)
            // Omit FILE_SHARE_WRITE and FILE_SHARE_DELETE: fails with os error 32
            // while any writer or delete-pending handle is still open.
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_NO_RECALL)
            .open(path);

        let mut file = match opened {
            Ok(f) => f,
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                ) =>
            {
                return ProbeOutcome::Locked {
                    progress: (size_hint, mtime_hint),
                };
            }
            Err(_) => return ProbeOutcome::Drop,
        };

        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
        if ok == 0 {
            return ProbeOutcome::Drop;
        }
        if info.dwFileAttributes
            & (FILE_ATTRIBUTE_DIRECTORY
                | FILE_ATTRIBUTE_HIDDEN
                | FILE_ATTRIBUTE_SYSTEM
                | CLOUD_DEHYDRATED_MASK)
            != 0
        {
            return ProbeOutcome::Drop;
        }
        let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        if size == 0 {
            return ProbeOutcome::Drop;
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        let mtime = (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
            | u64::from(info.ftLastWriteTime.dwLowDateTime);
        let meta = PassMeta {
            vol: info.dwVolumeSerialNumber,
            index,
            size,
            mtime,
        };
        let stamp = if compute_stamp {
            stamp_from_open_file(&mut file, meta.vol, meta.index, meta.size, meta.mtime)
        } else {
            None
        };
        ProbeOutcome::Ready { meta, stamp }
    }

    /// Lists `folder` with `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`:
    /// names, file ids, sizes and times straight from the directory, without
    /// opening (or downloading) any file. The directory handle is closed
    /// before returning.
    pub fn list_dir(folder: &Path) -> std::io::Result<Vec<DirEntryMeta>> {
        let handle = unsafe {
            CreateFileW(
                wide(folder).as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let _close = HandleGuard(handle);
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let vol = if unsafe { GetFileInformationByHandle(handle, &mut info) } != 0 {
            info.dwVolumeSerialNumber
        } else {
            0
        };
        // u64 words keep every record 8-byte aligned, as the struct needs.
        let mut buf = vec![0u64; 64 * 1024 / 8];
        let mut class = FileIdBothDirectoryRestartInfo;
        let mut out = Vec::new();
        loop {
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    handle,
                    class,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                )
            };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    break;
                }
                if class == FileIdBothDirectoryRestartInfo {
                    // A file system without this class (some network
                    // servers): the plain listing, without file ids.
                    return list_dir_plain(folder);
                }
                return Err(err);
            }
            class = FileIdBothDirectoryInfo;
            let base = buf.as_ptr() as *const u8;
            let name_at = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            let mut offset = 0usize;
            let filled = buf.len() * 8;
            loop {
                if offset + name_at > filled {
                    break;
                }
                // SAFETY: `offset` is 0 or a sum of the kernel's
                // `NextEntryOffset`s, so a record starts there, 8-byte
                // aligned, inside `buf`.
                let rec = unsafe { &*(base.add(offset) as *const FILE_ID_BOTH_DIR_INFO) };
                let len = rec.FileNameLength as usize / 2;
                if offset + name_at + len * 2 > filled {
                    break;
                }
                // SAFETY: the name is `FileNameLength` bytes of UTF-16 right
                // after the header, inside `buf` (checked above).
                let name_u16 = unsafe { std::slice::from_raw_parts(rec.FileName.as_ptr(), len) };
                let name = String::from_utf16_lossy(name_u16);
                if name != "." && name != ".." {
                    out.push(DirEntryMeta {
                        name,
                        vol,
                        index: rec.FileId as u64,
                        size: rec.EndOfFile.max(0) as u64,
                        mtime: rec.LastWriteTime as u64,
                        attrs: rec.FileAttributes,
                        is_dir: rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                    });
                }
                if rec.NextEntryOffset == 0 {
                    break;
                }
                offset += rec.NextEntryOffset as usize;
            }
        }
        Ok(out)
    }

    fn list_dir_plain(folder: &Path) -> std::io::Result<Vec<DirEntryMeta>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(folder)?.flatten() {
            // On Windows this comes from the directory listing: no open.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            out.push(DirEntryMeta {
                name: entry.file_name().to_string_lossy().into_owned(),
                vol: 0,
                index: 0,
                size: meta.file_size(),
                mtime: meta.last_write_time(),
                attrs: meta.file_attributes(),
                is_dir: meta.is_dir(),
            });
        }
        Ok(out)
    }

    struct HandleGuard(HANDLE);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// `C:\` for `C:\Users\me\Inbox`, `\\server\share\` for a share, a
    /// mount folder for a volume mounted in one.
    fn volume_root(folder: &Path) -> Option<String> {
        let mut buf = [0u16; 1024];
        let ok = unsafe {
            GetVolumePathNameW(wide(folder).as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
        };
        if ok == 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let root = String::from_utf16_lossy(&buf[..len]);
        Some(root.trim_end_matches('\\').to_string() + "\\")
    }

    /// Finds where the directory with file id `id` is now, on the volume
    /// `old_path` was on. `None` when it no longer exists (or the volume
    /// cannot open files by id, like FAT drives and network shares).
    pub fn locate_dir_by_id(old_path: &Path, id: (u32, u64)) -> Option<PathBuf> {
        let root = volume_root(old_path)?;
        let hint = unsafe {
            CreateFileW(
                wide(Path::new(&root)).as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if hint == INVALID_HANDLE_VALUE {
            return None;
        }
        let _close_hint = HandleGuard(hint);
        let desc = FILE_ID_DESCRIPTOR {
            dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 {
                FileId: id.1 as i64,
            },
        };
        let found = unsafe {
            OpenFileById(
                hint,
                &desc,
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL,
            )
        };
        if found == INVALID_HANDLE_VALUE {
            return None;
        }
        let _close_found = HandleGuard(found);
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(found, &mut info) } == 0
            || info.dwVolumeSerialNumber != id.0
            || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        {
            return None;
        }
        let mut buf = vec![0u16; 32 * 1024];
        let len = unsafe { GetFinalPathNameByHandleW(found, buf.as_mut_ptr(), buf.len() as u32, 0) }
            as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let raw = String::from_utf16_lossy(&buf[..len]);
        Some(PathBuf::from(super::super::strip_verbatim_str(&raw)))
    }

    /// Watches `ctx.folder` without holding a handle on it or on any folder
    /// above it (see [`super::spawn_folder_watcher`]).
    pub fn watch_folder(ctx: &WatchCtx<'_>) -> WatchEnd {
        const DRIVE_FIXED: u32 = 3;
        const DRIVE_RAMDISK: u32 = 6;
        let Some(root) = volume_root(ctx.folder) else {
            return WatchEnd::CouldNotOpen;
        };
        let kind = unsafe { GetDriveTypeW(wide(Path::new(&root)).as_ptr()) };
        if matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK) {
            // Change notifications always spell paths with `\`.
            let folder_s =
                super::super::strip_verbatim_str(&ctx.folder.to_string_lossy()).replace('/', "\\");
            let root_len = root.trim_end_matches('\\').len();
            let rel = folder_s
                .get(root_len..)
                .filter(|_| {
                    folder_s
                        .get(..root_len)
                        .is_some_and(|p| p.eq_ignore_ascii_case(root.trim_end_matches('\\')))
                })
                .map(|r| r.trim_matches('\\').to_lowercase());
            if let Some(rel) = rel.filter(|r| !r.is_empty()) {
                return watch_tree(ctx, &root, &rel);
            }
        }
        watch_poll(ctx)
    }

    /// Listens to the whole volume from its root (a handle there locks no
    /// folder a person renames) and keeps the events for `rel` (the watched
    /// folder, relative to the root, lower case).
    fn watch_tree(ctx: &WatchCtx<'_>, root: &str, rel: &str) -> WatchEnd {
        let handle = unsafe {
            CreateFileW(
                wide(Path::new(root)).as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            // The root cannot be opened (no permission on a mount folder,
            // for example): listing the folder still works.
            return watch_poll(ctx);
        }
        let _close = HandleGuard(handle);
        let io_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if io_event.is_null() {
            return WatchEnd::CouldNotOpen;
        }
        let _close_event = HandleGuard(io_event);

        let mut end = WatchEnd::CouldNotOpen;
        let mut buf = vec![0u32; buffer_bytes(false) / 4];
        let mut first = true;
        loop {
            if !(ctx.wanted)() {
                return WatchEnd::Dropped;
            }
            unsafe {
                let _ = ResetEvent(io_event);
            }
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = io_event;
            let issued = unsafe {
                ReadDirectoryChangesW(
                    handle,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 4) as u32,
                    1,
                    FILE_NOTIFY_CHANGE_FILE_NAME
                        | FILE_NOTIFY_CHANGE_DIR_NAME
                        | FILE_NOTIFY_CHANGE_LAST_WRITE
                        | FILE_NOTIFY_CHANGE_SIZE
                        | FILE_NOTIFY_CHANGE_ATTRIBUTES,
                    std::ptr::null_mut(),
                    &mut overlapped,
                    None,
                )
            };
            if issued == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                return if (ctx.wanted)() {
                    end
                } else {
                    WatchEnd::Dropped
                };
            }
            if first {
                // Listening from here on: what came before is found by a scan.
                first = false;
                ctx.started();
            }
            let wait_handles = [io_event, ctx.cancel.stop_event as _];
            let waited = unsafe { WaitForMultipleObjects(2, wait_handles.as_ptr(), 0, INFINITE) };
            if waited != WAIT_OBJECT_0 || !(ctx.wanted)() {
                unsafe {
                    let _ = CancelIoEx(handle, &overlapped);
                    let mut dummy = 0u32;
                    let _ = GetOverlappedResult(handle, &overlapped, &mut dummy, 1);
                }
                return if waited == WAIT_OBJECT_0 + 1 || !(ctx.wanted)() {
                    WatchEnd::Dropped
                } else {
                    end
                };
            }
            let mut bytes = 0u32;
            if unsafe { GetOverlappedResult(handle, &overlapped, &mut bytes, 0) } == 0 {
                return if (ctx.wanted)() {
                    end
                } else {
                    WatchEnd::Dropped
                };
            }
            end = WatchEnd::Stopped;
            if bytes == 0 {
                // Burst overflow: events were lost. Look at the folder again,
                // and check it was not renamed in the burst.
                if let Some(done) = ctx.check_folder() {
                    return done;
                }
                ctx.rescan();
                continue;
            }

            let mut check = false;
            let base = buf.as_ptr() as *const u8;
            let name_at = std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
            let mut offset = 0usize;
            let filled = bytes as usize;
            loop {
                if offset + name_at > filled {
                    break;
                }
                // SAFETY: `offset` is 0 or a sum of the kernel's
                // `NextEntryOffset`s: a DWORD-aligned record inside `buf`.
                let info = unsafe { &*(base.add(offset) as *const FILE_NOTIFY_INFORMATION) };
                let len = info.FileNameLength as usize / 2;
                if offset + name_at + len * 2 > filled {
                    break;
                }
                // SAFETY: the name lies inside the written part (checked above).
                let name_u16 = unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), len) };
                let full_rel = String::from_utf16_lossy(name_u16);
                let lower = full_rel.to_lowercase();
                match info.Action {
                    FILE_ACTION_ADDED | FILE_ACTION_RENAMED_NEW_NAME | FILE_ACTION_MODIFIED => {
                        if let Some(name) = name_in_folder(&full_rel, rel) {
                            ctx.arrival(name);
                        }
                    }
                    FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME => {
                        // The folder itself, or a folder above it, went away.
                        if lower == rel || rel.starts_with(&format!("{lower}\\")) {
                            check = true;
                        }
                    }
                    _ => {}
                }
                if info.NextEntryOffset == 0 {
                    break;
                }
                offset += info.NextEntryOffset as usize;
            }
            if check {
                if let Some(done) = ctx.check_folder() {
                    return done;
                }
            }
        }
    }

    /// Lists the folder every few seconds and passes on what is new or
    /// changed. No handle stays open between two listings.
    fn watch_poll(ctx: &WatchCtx<'_>) -> WatchEnd {
        let Ok(first) = list_dir(ctx.folder) else {
            return WatchEnd::CouldNotOpen;
        };
        let mut snapshot = poll_snapshot(&first);
        let mut interval = poll_interval(first.len());
        ctx.started();
        loop {
            let stopped = if ctx.cancel.stop_event == 0 {
                std::thread::sleep(interval);
                false
            } else {
                let ms = interval.as_millis() as u32;
                unsafe { WaitForSingleObject(ctx.cancel.stop_event as _, ms) == WAIT_OBJECT_0 }
            };
            if stopped || !(ctx.wanted)() {
                return WatchEnd::Dropped;
            }
            let entries = match list_dir(ctx.folder) {
                Ok(e) => e,
                Err(_) => {
                    return ctx.check_folder().unwrap_or(WatchEnd::Stopped);
                }
            };
            for entry in poll_changes(&snapshot, &entries) {
                ctx.arrival(&entry.name);
            }
            snapshot = poll_snapshot(&entries);
            interval = poll_interval(entries.len());
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub const NEVER_PROBED_ATTRS: u32 = 0;
    pub fn probe_file(_path: &Path, _compute_stamp: bool) -> ProbeOutcome {
        ProbeOutcome::Drop
    }
    pub fn list_dir(folder: &Path) -> std::io::Result<Vec<DirEntryMeta>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(folder)?.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64);
            out.push(DirEntryMeta {
                name: entry.file_name().to_string_lossy().into_owned(),
                vol: 0,
                index: 0,
                size: meta.len(),
                mtime,
                attrs: 0,
                is_dir: meta.is_dir(),
            });
        }
        Ok(out)
    }
    pub fn locate_dir_by_id(_old_path: &Path, _id: (u32, u64)) -> Option<PathBuf> {
        None
    }
    pub fn watch_folder(_ctx: &WatchCtx<'_>) -> WatchEnd {
        WatchEnd::Dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_names_cover_temp_download_and_system_entries() {
        for bad in [
            ".zc-123",
            "zero_tmp_abc",
            "photo.webp.tmp.9f2a",
            "desktop.ini",
            "Thumbs.db",
            "~$doc.png",
            "clip.mp4.crdownload",
            "pic.jpg.part",
            "pic.jpg.opdownload",
            "render.tmp",
        ] {
            assert!(is_ignored_name(bad), "{bad} must be ignored");
        }
        assert!(!is_ignored_name("photo.png"));
        assert!(!is_ignored_name("my.vacation.jpg"));
    }

    #[test]
    fn a_dotted_capital_i_keeps_the_name_inside_the_watched_folder() {
        // Lower-case `İ` is a byte longer; the name must still be the whole
        // file name, not a slice that reaches into the folder path.
        assert_eq!(
            name_in_folder("Inbox\\İzmir.png", "inbox"),
            Some("İzmir.png")
        );
        assert_eq!(
            name_in_folder("İİİİİİİ\\İzmir.png", &"İİİİİİİ".to_lowercase()),
            Some("İzmir.png")
        );
        assert_eq!(name_in_folder("Inbox\\Sub\\a.png", "inbox"), None);
        assert_eq!(name_in_folder("Other\\a.png", "inbox"), None);
        assert_eq!(name_in_folder("Inbox\\", "inbox"), None);
        assert_eq!(name_in_folder("Inbox", "inbox"), None);
    }

    #[cfg(windows)]
    #[test]
    fn probe_waits_while_writer_handle_is_open_and_rejects_zero_byte_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let zero = dir.path().join("firefox_placeholder.png");
        std::fs::File::create(&zero).unwrap();
        assert!(matches!(probe_candidate(&zero, false), ProbeOutcome::Drop));

        let active = dir.path().join("copying.png");
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&active)
            .unwrap();
        use std::io::Write;
        (&writer).write_all(b"half-written-bytes").unwrap();

        assert!(
            matches!(probe_candidate(&active, false), ProbeOutcome::Locked { .. }),
            "must report Locked while writer holds FILE_WRITE_DATA"
        );
        drop(writer);
        assert!(
            matches!(
                probe_candidate(&active, true),
                ProbeOutcome::Ready { stamp: Some(_), .. }
            ),
            "must succeed once writer closes handle"
        );
    }

    /// Test folders live under the build folder: `%TEMP%` is inside
    /// `AppData`, which watch folders refuse, and it should be a fixed drive.
    fn test_dir() -> tempfile::TempDir {
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"))
            .join("test-user-folders");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    #[derive(Debug)]
    enum Event {
        Settled(PathBuf),
        State { watching: bool, gone: bool },
        Moved { from: PathBuf, to: PathBuf },
    }

    struct TestHost {
        events: mpsc::Sender<Event>,
        room: Arc<AtomicBool>,
    }

    impl SettleHost for TestHost {
        fn settled(&self, file: SettledFile) {
            let _ = self.events.send(Event::Settled(file.path));
        }
        fn watch_state(&self, _rule: String, _gen: u64, watching: bool, gone: bool) {
            let _ = self.events.send(Event::State { watching, gone });
        }
        fn moved(&self, _rule: String, _gen: u64, from: PathBuf, to: PathBuf) {
            let _ = self.events.send(Event::Moved { from, to });
        }
        fn already_handled(&self, _rule: &str, entry: &DirEntryMeta) -> bool {
            entry.name.starts_with("old")
        }
        fn has_room(&self) -> bool {
            self.room.load(Ordering::SeqCst)
        }
    }

    fn coordinator(room: bool) -> (Sender<RawWatchMsg>, mpsc::Receiver<Event>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let room = Arc::new(AtomicBool::new(room));
        spawn_settle_coordinator(
            rx,
            TestHost {
                events: ev_tx,
                room: Arc::clone(&room),
            },
        );
        (tx, ev_rx, room)
    }

    fn wait_for(rx: &mpsc::Receiver<Event>, what: &str, mut ok: impl FnMut(&Event) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(ev) if ok(&ev) => return,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        panic!("timed out waiting for {what}");
    }

    /// A rescan of a folder with more files than one batch (and more than
    /// the old 2,000 cut-off counted with handled files) reaches every new
    /// file, skips handled ones, and drops nothing while the conversion
    /// queue is full: the files wait and settle once there is room.
    #[cfg(windows)]
    #[test]
    fn a_rescan_reaches_every_new_file_and_waits_while_the_queue_is_full() {
        let dir = test_dir();
        let folder = dir.path().join("Big");
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..2_100 {
            std::fs::write(folder.join(format!("old{i:04}.png")), b"x").unwrap();
        }
        for i in 0..(RESCAN_BATCH * 2 + 17) {
            std::fs::write(folder.join(format!("new{i:04}.png")), b"new bytes").unwrap();
        }
        let candidates = rescan_candidates(&folder, |e| e.name.starts_with("old"));
        assert_eq!(candidates.len(), RESCAN_BATCH * 2 + 17);

        let (tx, events, room) = coordinator(false);
        tx.send(RawWatchMsg::Rescan {
            rule_id: "r".into(),
            generation: None,
            folder: folder.clone(),
            cold_start: false,
        })
        .unwrap();
        // Queue full: nothing settles, nothing is lost.
        assert!(events.recv_timeout(Duration::from_millis(1_500)).is_err());
        room.store(true, Ordering::SeqCst);
        let mut seen = std::collections::HashSet::new();
        wait_for(&events, "every new file", |ev| {
            if let Event::Settled(p) = ev {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                assert!(name.starts_with("new"), "handled file {name} rescanned");
                seen.insert(name);
            }
            seen.len() == RESCAN_BATCH * 2 + 17
        });
        let _ = tx.send(RawWatchMsg::Stop);
    }

    /// The watch must not hold a handle on the folder or any folder above
    /// it: Windows then refuses to rename `Parent`. After the rename the
    /// watcher reports where the folder went, and files that were already
    /// there when the watch started are found by its first scan.
    #[cfg(windows)]
    #[test]
    fn watching_a_folder_never_locks_the_folders_above_it() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        let dir = test_dir();
        let parent = dir.path().join("Parent");
        let inbox = parent.join("Inbox");
        std::fs::create_dir_all(&inbox).unwrap();

        // The old placement (a handle on the folder itself) locks `Parent`.
        let held = std::fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&inbox)
            .unwrap();
        assert!(
            std::fs::rename(&parent, dir.path().join("Locked")).is_err(),
            "a handle on Inbox must lock its parent (test premise)"
        );
        drop(held);

        std::fs::write(inbox.join("early.png"), b"was here first").unwrap();
        let dir_id = file_index_id(&inbox);
        let (tx, events, _room) = coordinator(true);
        let cancel =
            spawn_folder_watcher("r".into(), 1, inbox.clone(), dir_id, tx.clone(), || true);
        wait_for(&events, "watching", |ev| {
            matches!(ev, Event::State { watching: true, .. })
        });
        wait_for(
            &events,
            "the catch-up scan",
            |ev| matches!(ev, Event::Settled(p) if p.ends_with("early.png")),
        );

        let renamed = dir.path().join("Parent2");
        std::fs::rename(&parent, &renamed).expect("parent must be renamable while watched");
        let moved_to = renamed.join("Inbox");
        wait_for(&events, "the move", |ev| match ev {
            Event::Moved { from, to } => {
                assert_eq!(from, &inbox);
                assert!(super::super::same_folder_path(
                    &to.to_string_lossy(),
                    &moved_to.to_string_lossy()
                ));
                true
            }
            Event::State { gone: true, .. } => panic!("reported deleted instead of moved"),
            _ => false,
        });
        cancel.cancel();

        // The rule follows the folder: a watch at the new path converts new files.
        let cancel =
            spawn_folder_watcher("r".into(), 2, moved_to.clone(), dir_id, tx.clone(), || true);
        let _ = tx.send(RawWatchMsg::SetRuleGen {
            rule_id: "r".into(),
            generation: 2,
        });
        wait_for(&events, "watching again", |ev| {
            matches!(ev, Event::State { watching: true, .. })
        });
        std::fs::write(moved_to.join("dropped.png"), b"new file").unwrap();
        wait_for(
            &events,
            "the dropped file",
            |ev| matches!(ev, Event::Settled(p) if p.ends_with("dropped.png")),
        );
        // And the renamed folder can be renamed (or deleted) again.
        std::fs::rename(&renamed, dir.path().join("Parent3")).expect("still not locked");
        cancel.cancel();
        let _ = tx.send(RawWatchMsg::Stop);
    }

    #[test]
    fn a_replacement_with_the_same_size_and_time_is_new() {
        use crate::watch_folders::state::WatchStateStore;
        let old = DirEntryMeta {
            name: "photo.png".into(),
            vol: 1,
            index: 2,
            size: 10,
            mtime: 20,
            attrs: 0,
            is_dir: false,
        };
        let before = poll_snapshot(std::slice::from_ref(&old));
        let mut store = WatchStateStore::default();
        store.record_existing(
            "r",
            old.name.clone(),
            old.vol,
            old.index,
            old.size,
            old.mtime,
        );
        for (vol, index, changed) in [(1, 3, true), (2, 2, true), (1, 0, false), (1, 2, false)] {
            let new = DirEntryMeta {
                vol,
                index,
                ..old.clone()
            };
            let stamp = SourceStamp {
                vol,
                index,
                size: new.size,
                mtime: new.mtime,
                sample_hash: 42,
            };
            let polled = !poll_changes(&before, std::slice::from_ref(&new)).is_empty();
            let rescan = !store.handled_by_meta("r", &new.name, new.metadata_stamp(), || true);
            let settled = !store.matches("r", &new.name, stamp);
            assert_eq!([polled, rescan, settled], [changed; 3]);
        }
    }

    #[test]
    fn a_polled_folder_reports_new_and_changed_files_only() {
        let entry = |name: &str, size: u64| DirEntryMeta {
            name: name.into(),
            vol: 0,
            index: 0,
            size,
            mtime: 1,
            attrs: 0,
            is_dir: false,
        };
        let before = poll_snapshot(&[entry("a.png", 1), entry("b.png", 2)]);
        let now = [entry("A.png", 1), entry("b.png", 3), entry("c.png", 1)];
        let changed: Vec<&str> = poll_changes(&before, &now)
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(changed, ["b.png", "c.png"]);
        assert_eq!(poll_interval(10), Duration::from_secs(2));
        assert_eq!(poll_interval(1_000_000), Duration::from_secs(30));
    }
}
