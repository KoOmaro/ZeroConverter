// ==============================================================================
// OWNERSHIP:
//   Tracks short-lived file and folder renames performed by ZeroConverter
//   itself (restoring a rejected/failed rename, swapping backup/original
//   names, settling folder names) so `ReadDirectoryChangesW` echoing those
//   renames back into `RenameConvert::handle` never triggers a second
//   decision or an infinite ping-pong loop (e.g. `.ogg` <-> `.mp3` on
//   Mismatch, Unknown, or Unreadable files).
// ==============================================================================
use super::apply::{self, FileIdentity};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Long enough to absorb `ReadDirectoryChangesW` delivery lag during heavy
/// bursts, short enough never to suppress a deliberate later retry.
const TTL: Duration = Duration::from_secs(5);

/// Explorer's Ctrl+Z often comes well after the conversion.
const UNDO_TTL: Duration = Duration::from_secs(60);

/// Hard cap on pending tokens so unconsumed entries (e.g. unwatched folders)
/// can never grow unbounded.
const MAX_ENTRIES: usize = 1024;

/// A kept conversion Explorer's Ctrl+Z may reverse: the result at `output`,
/// the original at `original`, and a hidden hard link to the original.
struct Undo {
    output: PathBuf,
    original: PathBuf,
    output_id: FileIdentity,
    link: PathBuf,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct SelfRenames {
    entries: HashMap<(String, String), Vec<Instant>>,
    undos: VecDeque<Undo>,
    sweeping: bool,
}

impl SelfRenames {
    fn key(from: &Path, to: &Path) -> Option<(String, String)> {
        let a = crate::watch_folders::norm_path_key(&from.to_string_lossy());
        let b = crate::watch_folders::norm_path_key(&to.to_string_lossy());
        if a.is_empty() || b.is_empty() || a == b {
            return None;
        }
        Some((a, b))
    }

    fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, deadlines| {
            deadlines.retain(|&exp| exp > now);
            !deadlines.is_empty()
        });
    }

    fn total_tokens(&self) -> usize {
        self.entries.values().map(Vec::len).sum()
    }

    pub(crate) fn record(&mut self, from: &Path, to: &Path, now: Instant) {
        let Some(k) = Self::key(from, to) else {
            return;
        };
        self.prune(now);
        if self.total_tokens() >= MAX_ENTRIES {
            // Drop the entry with the earliest deadline to keep memory bounded.
            if let Some(oldest_key) = self
                .entries
                .iter()
                .filter_map(|(k, v)| v.first().map(|&t| (t, k.clone())))
                .min_by_key(|(t, _)| *t)
                .map(|(_, k)| k)
            {
                if let Some(v) = self.entries.get_mut(&oldest_key) {
                    v.remove(0);
                    if v.is_empty() {
                        self.entries.remove(&oldest_key);
                    }
                }
            }
        }
        self.entries.entry(k).or_default().push(now + TTL);
    }

    pub(crate) fn cancel(&mut self, from: &Path, to: &Path) {
        let Some(k) = Self::key(from, to) else {
            return;
        };
        if let Some(v) = self.entries.get_mut(&k) {
            v.pop();
            if v.is_empty() {
                self.entries.remove(&k);
            }
        }
    }

    pub(crate) fn take(&mut self, old: &Path, new: &Path, now: Instant) -> bool {
        self.prune(now);
        let Some(k) = Self::key(old, new) else {
            return false;
        };
        let Some(v) = self.entries.get_mut(&k) else {
            return false;
        };
        if v.is_empty() {
            self.entries.remove(&k);
            return false;
        }
        v.remove(0);
        if v.is_empty() {
            self.entries.remove(&k);
        }
        true
    }
}

static SELF_RENAMES: OnceLock<Mutex<SelfRenames>> = OnceLock::new();

fn table() -> &'static Mutex<SelfRenames> {
    SELF_RENAMES.get_or_init(|| Mutex::new(SelfRenames::default()))
}

/// Renames `from` to `to` without replacing an existing target, registering
/// `(from, to)` BEFORE the OS call so the drive watcher cannot observe the
/// rename before suppression is armed. Rolls back the token if the OS call fails.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let now = Instant::now();
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(from, to, now);
    match zero_fs::rename_no_replace(from, to) {
        Ok(()) => Ok(()),
        Err(e) => {
            table()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel(from, to);
            Err(e)
        }
    }
}

/// Explorer can reverse a kept swap after the watch already reported our
/// move of the original. Only the converted file may use this second match.
///
/// Explorer's undo renames the result over the kept original without asking,
/// so `link` (a hard link to the original) is what gives the original back.
pub(super) fn record_undo(output: &Path, original: &Path, output_id: FileIdentity, link: PathBuf) {
    let mut t = table().lock().unwrap_or_else(|e| e.into_inner());
    let mut dropped = Vec::new();
    if t.undos.len() >= MAX_ENTRIES {
        dropped.extend(t.undos.pop_front());
    }
    t.undos.push_back(Undo {
        output: output.to_owned(),
        original: original.to_owned(),
        output_id,
        link,
        deadline: Instant::now() + UNDO_TTL,
    });
    let start_sweeper = !t.sweeping;
    t.sweeping = true;
    drop(t);
    dropped.iter().for_each(forget);
    if start_sweeper {
        std::thread::spawn(sweep);
    }
}

/// Removes expired undo links, then stops once none are left.
fn sweep() {
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let (expired, done) = take_expired(Instant::now());
        expired.iter().for_each(forget);
        if done {
            return;
        }
    }
}

fn take_expired(now: Instant) -> (Vec<Undo>, bool) {
    let mut t = table().lock().unwrap_or_else(|e| e.into_inner());
    let mut expired = Vec::new();
    while t.undos.front().is_some_and(|u| u.deadline <= now) {
        expired.extend(t.undos.pop_front());
    }
    let done = t.undos.is_empty();
    if done {
        t.sweeping = false;
    }
    (expired, done)
}

/// On quit: no Ctrl+Z can reach us any more.
pub(super) fn forget_undos() {
    let all: Vec<Undo> = table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .undos
        .drain(..)
        .collect();
    all.iter().for_each(forget);
}

/// Drops the link, unless it has become the only copy of the original.
// shortcut: a crash before this runs leaves the hidden `.zc-undo-*` folder.
fn forget(u: &Undo) {
    let original = apply::capture_identity(&u.original);
    if original.is_some() && original == apply::capture_identity(&u.link) {
        apply::drop_link(&u.link);
    } else {
        super::debug(&format!("undo link kept {:?}", u.link));
    }
}

/// Explorer's Ctrl+Z put the result over the kept original: send the result
/// to the Recycle Bin and give the original its name back. `false` when
/// nothing was changed, so the rename is handled like any other.
fn restore(u: &Undo) -> bool {
    if !u.link.exists() || !apply::recycle(&u.original) {
        super::debug(&format!("undo restore skipped {:?}", u.original));
        return false;
    }
    match rename_no_replace(&u.link, &u.original) {
        Ok(()) => apply::drop_link(&u.link),
        // The link stays: it is the only copy of the original now.
        Err(e) => super::debug(&format!("undo restore failed {:?}: {e}", u.link)),
    }
    true
}

pub(crate) fn consume(old: &Path, new: &Path) -> bool {
    let mut t = table().lock().unwrap_or_else(|e| e.into_inner());
    if t.take(old, new, Instant::now()) {
        return true;
    }
    let Some(i) = t
        .undos
        .iter()
        .rposition(|u| u.output == old && u.original == new)
    else {
        return false;
    };
    let Some(undo) = t.undos.remove(i) else {
        return false;
    };
    drop(t);
    let actual = apply::capture_identity(new);
    let matched = actual == Some(undo.output_id);
    super::debug(&format!(
        "undo {old:?} -> {new:?} expected={:?} actual={actual:?} matched={matched}",
        undo.output_id
    ));
    if !matched {
        forget(&undo);
        return false;
    }
    restore(&undo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumes_recorded_direction_once_and_ignores_reverse() {
        let mut t = SelfRenames::default();
        let now = Instant::now();
        let mp3 = Path::new(r"C:\Users\me\Desktop\voice.mp3");
        let ogg = Path::new(r"C:\Users\me\Desktop\voice.ogg");

        t.record(mp3, ogg, now);
        // Reverse direction (user retrying .ogg -> .mp3) is NOT suppressed.
        assert!(!t.take(ogg, mp3, now));
        // Matching direction (case-insensitive / slash-normalized) IS consumed once.
        assert!(t.take(
            Path::new("c:/users/me/desktop/VOICE.MP3"),
            Path::new(r"C:\Users\me\Desktop\Voice.OGG"),
            now
        ));
        // Second time is no longer suppressed.
        assert!(!t.take(mp3, ogg, now));
    }

    #[test]
    fn expires_after_ttl_and_cancels_on_failed_rename() {
        let mut t = SelfRenames::default();
        let now = Instant::now();
        let a = Path::new(r"C:\a\one.mp3");
        let b = Path::new(r"C:\a\one.ogg");

        t.record(a, b, now);
        t.cancel(a, b);
        assert!(!t.take(a, b, now));

        t.record(a, b, now);
        assert!(!t.take(a, b, now + TTL + Duration::from_millis(1)));
    }

    #[test]
    fn a_forgotten_undo_drops_the_link_unless_it_is_the_only_copy() {
        for replaced in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let original = dir.path().join("a.png");
            std::fs::write(&original, b"original").unwrap();
            let link_dir = dir.path().join(".zc-undo-test");
            std::fs::create_dir(&link_dir).unwrap();
            let link = link_dir.join("a.png");
            std::fs::hard_link(&original, &link).unwrap();
            if replaced {
                let result = dir.path().join("result");
                std::fs::write(&result, b"result").unwrap();
                std::fs::rename(&result, &original).unwrap();
            }
            forget(&Undo {
                output: dir.path().join("a.webp"),
                original,
                output_id: apply::capture_identity(&link).unwrap(),
                link: link.clone(),
                deadline: Instant::now(),
            });
            assert_eq!(link.exists(), replaced, "replaced={replaced}");
            assert_eq!(link_dir.exists(), replaced, "replaced={replaced}");
        }
    }

    #[test]
    fn failed_os_rename_rolls_back_suppression_token() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.mp3");
        let target = dir.path().join("missing.ogg");
        assert!(rename_no_replace(&missing, &target).is_err());
        assert!(!consume(&missing, &target));
    }

    #[test]
    fn successful_os_rename_arms_single_use_suppression() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("ping.mp3");
        let to = dir.path().join("ping.ogg");
        std::fs::write(&from, b"bytes").unwrap();
        rename_no_replace(&from, &to).unwrap();
        assert!(to.exists());
        assert!(consume(&from, &to));
        assert!(!consume(&from, &to));
    }
}
