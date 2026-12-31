//! The inputs of one automatic delivery plan, digested, so a pass can skip planning a Target it
//! found in sync before (`delivery_in_sync` in the Library database) while none of them changed.
//!
//! The digest covers the Resource's whole detail as the step read it (its row and head, receipts,
//! Targets, approvals and declined permissions, Off, delivery exclusions, Project withholding,
//! plugin decisions, and the copies the detail read inspected), the Target, the active harnesses
//! and the Harness configuration and environment, this build's version and rendering, and the `lstat` (device,
//! inode, size, modification and change times) of the delivered copy's folder, of every folder
//! from it down to each file, and of each file the receipt names. Any write to the copy changes
//! a change time, and adding or removing a file changes its folder's; an edit that restores every
//! one of those values is not seen. A stat whose times fall inside the racy window, or that has
//! no sub-second part (a filesystem with coarse times), is never digested, so a write in the same
//! tick as the stat is not hidden.

use domain::installation::{HarnessTarget, InstallationReceipt};
use engine::read_models::ResourceDetail;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How recent a stat's times may be and still be trusted not to share a tick with a write.
pub const RACY_WINDOW: Duration = Duration::from_secs(2);

/// One step's Resource detail and environment, digested once for all its Targets.
pub struct PlanInputs<'a> {
    detail: &'a ResourceDetail,
    shared: String,
    racy_window: Duration,
}

impl<'a> PlanInputs<'a> {
    pub fn new(
        detail: &'a ResourceDetail,
        environment: &impl std::fmt::Debug,
        racy_window: Duration,
    ) -> Self {
        Self {
            detail,
            shared: domain::digest::sha256_hex(format!(
                "{}\n{}\n{detail:?}\n{environment:?}",
                env!("CARGO_PKG_VERSION"),
                harnesses::catalog::RENDERING,
            )),
            racy_window,
        }
    }

    /// The digest of what planning `target` reads, or `None` when it cannot be described: a
    /// Project Target (its plan reads the Project's git state, which no digest here covers), no
    /// receipt at the Target, or a copy stat that is missing or too recent.
    pub fn digest(&self, target: &HarnessTarget) -> Option<String> {
        if target.scope != domain::resource::Scope::User {
            return None;
        }
        // The receipt itself is part of the detail digest.
        let receipt = self
            .detail
            .installation_receipts
            .iter()
            .find(|receipt| receipt.target_id == target.id)?;
        let copy = copy_stat(receipt, self.racy_window)?;
        Some(domain::digest::sha256_hex(format!(
            "{}\n{target:?}\n{copy:?}",
            self.shared
        )))
    }
}

type FileStat = (u64, u64, u64, i64, i64, i64, i64);

/// The `lstat` of the copy's folder, of every folder from it down to each file, and of each
/// file the receipt names; `None` when any is missing or too recent to trust.
fn copy_stat(receipt: &InstallationReceipt, racy_window: Duration) -> Option<Vec<FileStat>> {
    let root = PathBuf::from(&receipt.artifact_root);
    let mut paths = vec![root.clone()];
    for file in &receipt.files {
        let file = Path::new(&file.absolute_path);
        let mut folder = file.parent();
        while let Some(current) = folder {
            if current == root || !current.starts_with(&root) {
                break;
            }
            paths.push(current.to_path_buf());
            folder = current.parent();
        }
        paths.push(file.to_path_buf());
    }
    paths.sort_unstable();
    paths.dedup();
    let trusted_before = SystemTime::now().checked_sub(racy_window)?;
    paths
        .iter()
        .map(|path| {
            let metadata = std::fs::symlink_metadata(path).ok()?;
            let changed = SystemTime::UNIX_EPOCH
                + Duration::new(
                    u64::try_from(metadata.ctime()).ok()?,
                    u32::try_from(metadata.ctime_nsec()).ok()?,
                );
            let modified = metadata.modified().ok()?;
            let coarse = metadata.mtime_nsec() == 0 && metadata.ctime_nsec() == 0;
            (changed.max(modified) < trusted_before && !coarse).then(|| {
                (
                    metadata.dev(),
                    metadata.ino(),
                    metadata.size(),
                    metadata.mtime(),
                    metadata.mtime_nsec(),
                    metadata.ctime(),
                    metadata.ctime_nsec(),
                )
            })
        })
        .collect()
}
