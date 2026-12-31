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

pub const OWN_HARNESS_WRITE_ECHO_WINDOW: Duration = Duration::from_secs(2);

/// Most entries a fingerprint reads; a larger folder is never taken for an echo.
const MAX_FINGERPRINT_ENTRIES: usize = 512;

#[derive(Clone, Debug, Default)]
pub struct OwnHarnessWrites {
    writes: Arc<Mutex<Vec<OwnHarnessWrite>>>,
}

#[derive(Debug)]
struct OwnHarnessWrite {
    root: PathBuf,
    at: Instant,
    fingerprint: Option<Fingerprint>,
    taken: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fingerprint {
    Absent,
    Present(u64),
}

impl OwnHarnessWrites {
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
                taken: false,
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

    /// Whether every path is under a folder that is still as this process left it. Reads each
    /// folder at most once, so call it off the foreground.
    #[must_use]
    pub fn covers_all(&self, paths: &[PathBuf], now: Instant) -> bool {
        // Reading the folders can be slow, so it must not hold up a delivery recording its own.
        let recorded = {
            let mut writes = self.lock();
            prune(&mut writes, now);
            writes
                .iter()
                .filter(|write| write.fingerprint.is_some())
                .map(|write| (write.root.clone(), write.fingerprint))
                .collect::<Vec<_>>()
        };
        let mut unchanged = vec![None; recorded.len()];
        !paths.is_empty()
            && paths.iter().all(|path| {
                recorded
                    .iter()
                    .zip(&mut unchanged)
                    .any(|((root, written), unchanged)| {
                        path.starts_with(root)
                            && *unchanged.get_or_insert_with(|| *written == fingerprint(root))
                    })
            })
    }

    /// The folders written since the last call, as far back as an echo can still be recognised:
    /// the watcher's report of an older write is handled as any other change.
    #[must_use]
    pub fn take_written(&self) -> Vec<PathBuf> {
        self.lock()
            .iter_mut()
            .filter_map(|write| {
                (!std::mem::replace(&mut write.taken, true)).then(|| write.root.clone())
            })
            .collect()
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
            let folder = root.join(&relative);
            engine::folder_access::refuse_waiting(&folder).ok()?;
            let mut entries = std::fs::read_dir(folder)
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

        assert_eq!(writes.take_written(), std::slice::from_ref(&skill));
        assert_eq!(writes.take_written(), [] as [PathBuf; 0]);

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
