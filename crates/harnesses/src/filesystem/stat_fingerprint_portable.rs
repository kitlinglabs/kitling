//! Without Unix stat fields no fingerprint is taken: every check reads the files again.

use std::path::Path;
use std::time::SystemTime;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StatFingerprint;

impl StatFingerprint {
    pub(crate) fn take<'a>(
        _files: impl IntoIterator<Item = &'a Path>,
        _checked_from: SystemTime,
    ) -> Option<Self> {
        None
    }

    pub(crate) const fn holds(&self, _quarantine: &Path) -> bool {
        false
    }
}
