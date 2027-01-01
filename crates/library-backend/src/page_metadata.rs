//! What a page of Resources that wait reads once for all of them: saying what has each one's
//! place compares it with every copy of every other Resource.

use crate::{SqliteLibraryBackend, SqliteLibraryBackendError, copy_files::same_path};
use domain::library::LibrarySnapshot;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use storage::library_store::LibraryStore;

/// Held only while [`SqliteLibraryBackend::sharing_metadata`] runs, by this backend alone: a
/// clone, which may write at the same time, starts without it.
#[derive(Default)]
pub(crate) struct PageMetadata(Mutex<Option<Shared>>);

#[derive(Default)]
struct Shared {
    metadata: Option<Arc<LibrarySnapshot>>,
    /// Where each path leads; `None` for one that leads nowhere.
    resolved: HashMap<PathBuf, Option<PathBuf>>,
}

impl Clone for PageMetadata {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for PageMetadata {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PageMetadata")
    }
}

impl SqliteLibraryBackend {
    /// Runs `read`, in which [`Self::library_metadata`] reads the Library once, and
    /// [`Self::is_same_path`] each path.
    pub(super) fn sharing_metadata<T>(&self, read: impl FnOnce() -> T) -> T {
        struct Forget<'a>(&'a PageMetadata);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
        }
        *self
            .page_metadata
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Shared::default());
        let _forget = Forget(&self.page_metadata);
        read()
    }

    pub(super) fn library_metadata(
        &self,
    ) -> Result<Arc<LibrarySnapshot>, SqliteLibraryBackendError> {
        let read = || {
            self.with_projection_index_store(LibraryStore::authoritative_metadata_snapshot)
                .map(Arc::new)
        };
        let mut held = self
            .page_metadata
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(shared) = held.as_mut() else {
            drop(held);
            return read();
        };
        if let Some(metadata) = &shared.metadata {
            return Ok(Arc::clone(metadata));
        }
        let metadata = read()?;
        shared.metadata = Some(Arc::clone(&metadata));
        drop(held);
        Ok(metadata)
    }

    /// [`same_path`], asking the disk about each path once for a page.
    pub(super) fn is_same_path(&self, left: &Path, right: &Path) -> bool {
        if left == right {
            return true;
        }
        let mut held = self
            .page_metadata
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(shared) = held.as_mut() else {
            drop(held);
            return same_path(left, right);
        };
        for path in [left, right] {
            if !shared.resolved.contains_key(path) {
                shared
                    .resolved
                    .insert(path.to_path_buf(), path.canonicalize().ok());
            }
        }
        matches!(
            (shared.resolved.get(left), shared.resolved.get(right)),
            (Some(Some(left)), Some(Some(right))) if left == right
        )
    }
}
