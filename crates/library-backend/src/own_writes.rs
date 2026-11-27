//! Harness folders this process just wrote.
//!
//! A delivery, restore, or removal records the folders it changed when it commits, so the
//! filesystem watcher's report of that same change (its echo) is not taken for an outside edit
//! that needs another source scan.

use std::{
    hash::{Hash as _, Hasher as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

/// How long after a write the watcher's report of it is taken for its echo.
pub const OWN_HARNESS_WRITE_ECHO_WINDOW: Duration = Duration::from_secs(2);

/// Most entries a fingerprint reads; a larger folder is never taken for an echo.
const MAX_FINGERPRINT_ENTRIES: usize = 512;

/// The harness folders this Library's lanes wrote recently. Clones share one journal.
#[derive(Clone, Debug, Default)]
pub struct OwnHarnessWrites {
    writes: Arc<Mutex<Vec<OwnHarnessWrite>>>,
}

#[derive(Debug)]
struct OwnHarnessWrite {
    root: PathBuf,
    at: Instant,
    /// What the folder held right after the write; `None` when it could not be read whole.
    fingerprint: Option<Fingerprint>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fingerprint {
    Absent,
    Present(u64),
}

impl OwnHarnessWrites {
    /// Records that a committed write left each of `roots` as it is now.
    pub fn record(&self, roots: impl IntoIterator<Item = PathBuf>, now: Instant) {
        let mut roots = roots.into_iter().collect::<Vec<_>>();
        roots.sort();
        roots.dedup();
        let written = roots
            .into_iter()
            .map(|root| OwnHarnessWrite {
                fingerprint: fingerprint(&root),
                root,
                at: now,
            })
            .collect::<Vec<_>>();
        if written.is_empty() {
            return;
        }
        let mut writes = self.lock();
        prune(&mut writes, now);
        writes.retain(|write| !written.iter().any(|new| new.root == write.root));
        writes.extend(written);
    }

    /// Whether every one of `paths` lies in a folder written within the echo window that still
    /// holds exactly what the write left: the change reported there is the write's own echo.
    #[must_use]
    pub fn covers_all(&self, paths: &[PathBuf], now: Instant) -> bool {
        let mut writes = self.lock();
        prune(&mut writes, now);
        !paths.is_empty()
            && paths.iter().all(|path| {
                writes.iter().any(|write| {
                    path.starts_with(&write.root)
                        && write.fingerprint.is_some()
                        && write.fingerprint == fingerprint(&write.root)
                })
            })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<OwnHarnessWrite>> {
        self.writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn prune(writes: &mut Vec<OwnHarnessWrite>, now: Instant) {
    writes.retain(|write| now.saturating_duration_since(write.at) <= OWN_HARNESS_WRITE_ECHO_WINDOW);
}

/// Every entry under `root` (itself included, links not followed) by relative path, kind,
/// length, and modification time.
fn fingerprint(root: &Path) -> Option<Fingerprint> {
    let metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some(Fingerprint::Absent);
        }
        Err(_) => return None,
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut pending = vec![(PathBuf::new(), metadata)];
    let mut seen = 0_usize;
    while let Some((relative, metadata)) = pending.pop() {
        seen += 1;
        if seen > MAX_FINGERPRINT_ENTRIES {
            return None;
        }
        relative.hash(&mut hasher);
        metadata.file_type().is_dir().hash(&mut hasher);
        metadata.file_type().is_symlink().hash(&mut hasher);
        metadata.len().hash(&mut hasher);
        metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
            .hash(&mut hasher);
        if metadata.file_type().is_dir() {
            let mut entries = std::fs::read_dir(root.join(&relative))
                .ok()?
                .map(|entry| {
                    let entry = entry.ok()?;
                    Some((relative.join(entry.file_name()), entry.metadata().ok()?))
                })
                .collect::<Option<Vec<_>>>()?;
            entries.sort_by(|left, right| right.0.cmp(&left.0));
            pending.extend(entries);
        }
    }
    Some(Fingerprint::Present(hasher.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_folder_covers_its_echo_until_it_changes_again_or_the_window_ends()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let skill = home.path().join("skills/pdf");
        std::fs::create_dir_all(&skill)?;
        std::fs::write(skill.join("SKILL.md"), "one")?;
        let writes = OwnHarnessWrites::default();
        let written = Instant::now();
        writes.record([skill.clone()], written);

        let echo = [skill.join("SKILL.md")];
        assert!(writes.covers_all(&echo, written));
        assert!(!writes.covers_all(&[home.path().join("skills/other")], written));
        assert!(!writes.covers_all(&[], written));
        assert!(!writes.covers_all(
            &echo,
            written + OWN_HARNESS_WRITE_ECHO_WINDOW + Duration::from_millis(1)
        ));

        writes.record([skill.clone()], written);
        std::fs::write(skill.join("notes.md"), "the user's own edit")?;
        assert!(!writes.covers_all(&echo, written));
        Ok(())
    }

    #[test]
    fn a_removed_folder_covers_its_echo_while_it_stays_gone()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let skill = home.path().join("skills/pdf");
        let writes = OwnHarnessWrites::default();
        let written = Instant::now();
        writes.record([skill.clone()], written);
        assert!(writes.covers_all(std::slice::from_ref(&skill), written));
        std::fs::create_dir_all(&skill)?;
        assert!(!writes.covers_all(std::slice::from_ref(&skill), written));
        Ok(())
    }
}
