//! Verified canonical bytes shared by storage and Harness adapters.

use std::collections::HashSet;

use domain::identifiers::CanonicalRelativePath;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CanonicalBundleFile {
    pub relative_path: String,
    pub content: Vec<u8>,
    pub executable: bool,
    pub media_type: String,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CanonicalBundleError {
    #[error("canonical bundle must contain at least one file")]
    Empty,
    #[error("canonical bundle path is unsafe: {0}")]
    UnsafePath(String),
    #[error("canonical bundle repeats path: {0}")]
    DuplicatePath(String),
}

/// Verified canonical bytes passed from a Library adapter to Harness adapters.
///
/// Storage verifies byte sizes and digests before constructing this value. The constructor keeps
/// the remaining cross-adapter invariant local: files are non-empty, uniquely named, and use only
/// normal relative path components.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CanonicalBundle {
    files: Vec<CanonicalBundleFile>,
}

impl CanonicalBundle {
    pub fn from_verified_files(
        files: Vec<CanonicalBundleFile>,
    ) -> Result<Self, CanonicalBundleError> {
        if files.is_empty() {
            return Err(CanonicalBundleError::Empty);
        }
        let mut paths = HashSet::with_capacity(files.len());
        for file in &files {
            if CanonicalRelativePath::try_new(file.relative_path.clone()).is_err() {
                return Err(CanonicalBundleError::UnsafePath(file.relative_path.clone()));
            }
            if !paths.insert(file.relative_path.as_str()) {
                return Err(CanonicalBundleError::DuplicatePath(
                    file.relative_path.clone(),
                ));
            }
        }
        Ok(Self { files })
    }

    #[must_use]
    pub fn files(&self) -> &[CanonicalBundleFile] {
        &self.files
    }
}

impl IntoIterator for CanonicalBundle {
    type Item = CanonicalBundleFile;
    type IntoIter = std::vec::IntoIter<CanonicalBundleFile>;

    fn into_iter(self) -> Self::IntoIter {
        self.files.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> CanonicalBundleFile {
        CanonicalBundleFile {
            relative_path: path.to_owned(),
            content: Vec::new(),
            executable: false,
            media_type: "text/plain".to_owned(),
        }
    }

    #[test]
    fn verified_bundle_rejects_unsafe_and_duplicate_paths() {
        for path in [
            "../escape".to_owned(),
            "bad\0path".to_owned(),
            "x".repeat(4_097),
        ] {
            assert!(
                matches!(
                    CanonicalBundle::from_verified_files(vec![file(&path)]),
                    Err(CanonicalBundleError::UnsafePath(_))
                ),
                "{path:?}"
            );
        }
        assert!(matches!(
            CanonicalBundle::from_verified_files(vec![file("README.md"), file("README.md")]),
            Err(CanonicalBundleError::DuplicatePath(_))
        ));
        assert!(CanonicalBundle::from_verified_files(vec![file("docs/guide.md")]).is_ok());
    }
}
