// ==============================================================================
// OWNERSHIP:
//   Dedicated directory watcher + non-blocking two-stage settle coordinator for
//   continuous auto-convert folders:
//   - Opens `ReadDirectoryChangesW` (`bWatchSubtree = 0`) only on configured
//     folders, never on drive roots.
//   - Guards against cloud placeholder hydration (`FILE_FLAG_OPEN_NO_RECALL` +
//     `RECALL_ON_DATA_ACCESS | RECALL_ON_OPEN | OFFLINE`), Firefox/Blender
//     0-byte placeholders and `.part`/`.crdownload` companions, and half-written
//     copies (`share_mode(FILE_SHARE_READ)` without `FILE_SHARE_WRITE`).
// ==============================================================================
use super::state::{file_index_id, stamp_from_open_file, SourceStamp};
use crate::rename_convert::watch::{buffer_bytes, is_remote_root, keep_watching, WatchEnd};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Cancels a blocking `ReadDirectoryChangesW` call immediately when a watched
/// folder is paused, removed, renamed, or when the application shuts down.
/// Holding the inner mutex across `CancelIoEx` and clearing `None` before
/// `CloseHandle` prevents any handle-reuse race.
#[derive(Default)]
pub struct WatcherCancel(Mutex<Option<isize>>);

impl WatcherCancel {
    pub fn cancel(&self) {
        #[cfg(windows)]
        if let Some(raw) = *self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            // SAFETY: `raw` is a live `CreateFileW` directory handle because the
            // watcher thread clears `self.0` under this same mutex before `CloseHandle`.
            unsafe {
                let _ = windows_sys::Win32::System::IO::CancelIoEx(raw as _, std::ptr::null());
            }
        }
    }

    #[cfg(windows)]
    fn set(&self, raw: isize) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(raw);
    }

    #[cfg(windows)]
    fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Quiet window after the most recent filesystem event before Pass 1 probes.
const QUIET_DEBOUNCE: Duration = Duration::from_millis(300);
/// Confirmation gap between Pass 1 and Pass 2 (handle closed in between so
/// browser `:Zone.Identifier` ADS writes and Defender scans finish cleanly).
const CONFIRM_GAP: Duration = Duration::from_millis(200);
/// Maximum time a locked file with zero `(size, mtime)` progress stays pending.
const MAX_STALL: Duration = Duration::from_secs(30);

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
    Arrival {
        rule_id: String,
        path: PathBuf,
    },
    Rescan {
        rule_id: String,
        folder: PathBuf,
    },
    WatchState {
        rule_id: String,
        watching: bool,
        replaced_or_deleted: bool,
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
    next_check: Instant,
    backoff: Duration,
    last_progress: (u64, u64),
    stall_since: Instant,
    pass1: Option<PassMeta>,
}

/// Runs the single background settle coordinator thread (`zc-watch-settle`).
pub fn spawn_settle_coordinator(
    rx: mpsc::Receiver<RawWatchMsg>,
    on_settled: impl Fn(SettledFile) + Send + 'static,
    on_watch_state: impl Fn(String, bool, bool) + Send + 'static,
) {
    let _ = std::thread::Builder::new()
        .name("zc-watch-settle".into())
        .spawn(move || {
            let mut pending: HashMap<(String, String), PendingEntry> = HashMap::new();
            loop {
                let now = Instant::now();
                let next_wake = pending.values().map(|p| p.next_check).min();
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

                if let Some(m) = msg {
                    match m {
                        RawWatchMsg::Stop => break,
                        RawWatchMsg::DropRule { rule_id } => {
                            pending.retain(|(rid, _), _| rid != &rule_id);
                        }
                        RawWatchMsg::WatchState {
                            rule_id,
                            watching,
                            replaced_or_deleted,
                        } => {
                            if !watching {
                                pending.retain(|(rid, _), _| rid != &rule_id);
                            }
                            on_watch_state(rule_id, watching, replaced_or_deleted);
                        }
                        RawWatchMsg::Arrival { rule_id, path } => {
                            queue_arrival(&mut pending, rule_id, path, Instant::now());
                        }
                        RawWatchMsg::Rescan { rule_id, folder } => {
                            if let Ok(entries) = std::fs::read_dir(&folder) {
                                let t = Instant::now();
                                for entry in entries.flatten().take(2_000) {
                                    queue_arrival(&mut pending, rule_id.clone(), entry.path(), t);
                                }
                            }
                        }
                    }
                }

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
                    let need_stamp = entry.pass1.is_some();
                    match probe_candidate(&entry.path, need_stamp) {
                        ProbeOutcome::Drop => {}
                        ProbeOutcome::Locked { progress } => {
                            entry.pass1 = None;
                            if progress != entry.last_progress && progress != (0, 0) {
                                entry.last_progress = progress;
                                entry.stall_since = now;
                                entry.backoff = Duration::from_millis(500);
                            } else if now.saturating_duration_since(entry.stall_since) >= MAX_STALL
                            {
                                // Writer stalled >30s; when it eventually closes handle,
                                // ReadDirectoryChangesW emits MODIFIED and re-queues it.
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
                                    on_settled(SettledFile {
                                        rule_id: entry.rule_id,
                                        path: entry.path,
                                        stamp,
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
        });
}

fn queue_arrival(
    pending: &mut HashMap<(String, String), PendingEntry>,
    rule_id: String,
    path: PathBuf,
    now: Instant,
) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if is_ignored_name(name) {
        return;
    }
    let file_key = name.to_lowercase();
    let key = (rule_id.clone(), file_key);
    match pending.get_mut(&key) {
        Some(existing) => {
            existing.path = path;
            existing.pass1 = None;
            existing.next_check = now + QUIET_DEBOUNCE;
        }
        None => {
            pending.insert(
                key,
                PendingEntry {
                    rule_id,
                    path,
                    next_check: now + QUIET_DEBOUNCE,
                    backoff: Duration::from_millis(150),
                    last_progress: (0, 0),
                    stall_since: now,
                    pass1: None,
                },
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

/// Spawns a dedicated resilient directory watcher thread for one rule.
pub fn spawn_folder_watcher(
    rule_id: String,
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
            keep_watching(
                || {
                    // Verify directory identity if recorded: if the parent drive is
                    // online and the folder was deleted or replaced by a different
                    // directory at the same path, pause instead of ambushing it.
                    if platform::is_deleted_or_replaced(&folder, expected_dir_id) {
                        let _ = tx.send(RawWatchMsg::WatchState {
                            rule_id: rule_id.clone(),
                            watching: false,
                            replaced_or_deleted: true,
                        });
                        return WatchEnd::Dropped;
                    }
                    let end = platform::watch_single_folder(
                        &rule_id,
                        &folder,
                        expected_dir_id,
                        &tx,
                        &still_wanted,
                        &cancel_thread,
                    );
                    if end != WatchEnd::Dropped {
                        let _ = tx.send(RawWatchMsg::WatchState {
                            rule_id: rule_id.clone(),
                            watching: false,
                            replaced_or_deleted: false,
                        });
                    }
                    end
                },
                &still_wanted,
                std::thread::sleep,
            );
        });
    cancel
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, ReadDirectoryChangesW, BY_HANDLE_FILE_INFORMATION,
        FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_RENAMED_NEW_NAME,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE,
        FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
        FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_FILE_NAME,
        FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    const CLOUD_DEHYDRATED_MASK: u32 = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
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

    /// True when the drive/parent volume is online, yet `folder` itself was
    /// deleted or replaced by a different NTFS directory (`expected_dir_id`).
    pub fn is_deleted_or_replaced(folder: &Path, expected_dir_id: Option<(u32, u64)>) -> bool {
        if !folder.exists() {
            // Distinguish unplugged drive (`E:\` gone) from a deleted folder on
            // an online drive (`C:\Users\me\Desktop` still exists).
            let drive_online = folder
                .ancestors()
                .skip(1)
                .any(|anc| !anc.as_os_str().is_empty() && anc.is_dir());
            return drive_online;
        }
        if let Some((exp_vol, exp_idx)) = expected_dir_id {
            if exp_vol != 0 && exp_idx != 0 {
                if let Some((cur_vol, cur_idx)) = file_index_id(folder) {
                    if cur_vol != 0 && cur_idx != 0 && (cur_vol != exp_vol || cur_idx != exp_idx) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn watch_single_folder(
        rule_id: &str,
        folder: &Path,
        expected_dir_id: Option<(u32, u64)>,
        tx: &Sender<RawWatchMsg>,
        still_wanted: &dyn Fn() -> bool,
        cancel: &WatcherCancel,
    ) -> WatchEnd {
        let root_str = folder.to_string_lossy().trim_end_matches('\\').to_string() + "\\";
        let handle = unsafe {
            CreateFileW(
                wide(Path::new(&root_str)).as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return WatchEnd::CouldNotOpen;
        }
        cancel.set(handle as isize);
        if !still_wanted() {
            cancel.clear();
            unsafe { CloseHandle(handle) };
            return WatchEnd::Dropped;
        }
        let remote = is_remote_root(&root_str);
        let _ = tx.send(RawWatchMsg::WatchState {
            rule_id: rule_id.to_string(),
            watching: true,
            replaced_or_deleted: false,
        });

        let mut end = WatchEnd::CouldNotOpen;
        let mut buf = vec![0u32; buffer_bytes(remote) / 4];

        loop {
            let mut bytes = 0u32;
            let ok = unsafe {
                ReadDirectoryChangesW(
                    handle,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 4) as u32,
                    0, // Top-level directory only: isolates .zc-* and zero_tmp_* scratch dirs
                    FILE_NOTIFY_CHANGE_FILE_NAME
                        | FILE_NOTIFY_CHANGE_LAST_WRITE
                        | FILE_NOTIFY_CHANGE_SIZE
                        | FILE_NOTIFY_CHANGE_ATTRIBUTES,
                    &mut bytes,
                    std::ptr::null_mut(),
                    None,
                )
            };
            if ok == 0 {
                if !still_wanted() {
                    end = WatchEnd::Dropped;
                }
                break;
            }
            end = WatchEnd::Stopped;
            if !still_wanted() {
                end = WatchEnd::Dropped;
                break;
            }
            if is_deleted_or_replaced(folder, expected_dir_id) {
                cancel.clear();
                unsafe { CloseHandle(handle) };
                let _ = tx.send(RawWatchMsg::WatchState {
                    rule_id: rule_id.to_string(),
                    watching: false,
                    replaced_or_deleted: true,
                });
                return WatchEnd::Dropped;
            }
            if bytes == 0 {
                // Local burst overflow: rescan just this watch folder.
                let _ = tx.send(RawWatchMsg::Rescan {
                    rule_id: rule_id.to_string(),
                    folder: folder.to_path_buf(),
                });
                continue;
            }

            let base = buf.as_ptr() as *const u8;
            let mut offset = 0usize;
            let filled = bytes as usize;
            loop {
                if offset + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName) > filled {
                    break;
                }
                let info = unsafe { &*(base.add(offset) as *const FILE_NOTIFY_INFORMATION) };
                let len = info.FileNameLength as usize / 2;
                if offset + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName) + len * 2
                    > filled
                {
                    break;
                }
                let name_u16 = unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), len) };
                let rel = String::from_utf16_lossy(name_u16);
                if matches!(
                    info.Action,
                    FILE_ACTION_ADDED | FILE_ACTION_RENAMED_NEW_NAME | FILE_ACTION_MODIFIED
                ) && !is_ignored_name(&rel)
                {
                    let _ = tx.send(RawWatchMsg::Arrival {
                        rule_id: rule_id.to_string(),
                        path: folder.join(&rel),
                    });
                }
                if info.NextEntryOffset == 0 {
                    break;
                }
                offset += info.NextEntryOffset as usize;
            }
        }
        cancel.clear();
        unsafe { CloseHandle(handle) };
        end
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub fn probe_file(_path: &Path, _compute_stamp: bool) -> ProbeOutcome {
        ProbeOutcome::Drop
    }
    pub fn is_deleted_or_replaced(_folder: &Path, _expected_dir_id: Option<(u32, u64)>) -> bool {
        false
    }
    pub fn watch_single_folder(
        _rule_id: &str,
        _folder: &Path,
        _expected_dir_id: Option<(u32, u64)>,
        _tx: &Sender<RawWatchMsg>,
        _still_wanted: &dyn Fn() -> bool,
        _cancel: &WatcherCancel,
    ) -> WatchEnd {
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
}
