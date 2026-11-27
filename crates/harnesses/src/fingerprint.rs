use domain::resource::ResourceFile;
use sha2::{Digest as _, Sha256};

/// Shape of an entry found under a tracked artifact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetEntryKind {
    File,
    Symlink,
    Special,
}

impl TargetEntryKind {
    const fn wire_name(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Symlink => "symlink",
            Self::Special => "special",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifactEntry {
    pub path: String,
    pub digest: String,
    pub executable: bool,
    pub kind: TargetEntryKind,
    pub size: u64,
}

#[must_use]
pub fn sha256(content: impl AsRef<[u8]>) -> String {
    domain::digest::sha256_hex(content)
}

/// The bundle digest of a discovered manifest, the same one a Resource with those files stores.
#[must_use]
pub fn bundle_fingerprint(files: &[ResourceFile]) -> String {
    domain::identifiers::BundleDigest::of_manifest(files).to_string()
}

/// Fingerprints a Target's observed entries, independent of their order.
///
/// The digest is SHA-256 over the path-sorted entries, one `path\0kind\0digest\0x|-` line
/// each, joined by `\n`. Persisted plans and receipts compare against this exact encoding.
#[must_use]
pub fn target_fingerprint(entries: &[TargetArtifactEntry]) -> String {
    let mut sorted = entries.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| left.path.cmp(&right.path));
    let mut hasher = Sha256::new();
    for (index, entry) in sorted.into_iter().enumerate() {
        if index > 0 {
            hasher.update(b"\n");
        }
        hasher.update(entry.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(entry.kind.wire_name().as_bytes());
        hasher.update(b"\0");
        hasher.update(entry.digest.as_bytes());
        hasher.update(if entry.executable { b"\0x" } else { b"\0-" });
    }
    domain::digest::finalize_hex(hasher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_match_current_golden_values() {
        let files = vec![
            ResourceFile {
                relative_path: "scripts/check.sh".to_owned(),
                digest: "def".to_owned(),
                size: 1,
                media_type: "text/plain".to_owned(),
                executable: true,
            },
            ResourceFile {
                relative_path: "SKILL.md".to_owned(),
                digest: "abc".to_owned(),
                size: 1,
                media_type: "text/markdown".to_owned(),
                executable: false,
            },
        ];
        assert_eq!(
            bundle_fingerprint(&files),
            "sha256:9624b3ada9752ac4cca7fdea73bba79bb9634ca3329a4d871db9607a2c9b0216"
        );
        let entries = vec![
            TargetArtifactEntry {
                path: "/tmp/b".to_owned(),
                digest: "def".to_owned(),
                executable: true,
                kind: TargetEntryKind::File,
                size: 1,
            },
            TargetArtifactEntry {
                path: "/tmp/a".to_owned(),
                digest: "abc".to_owned(),
                executable: false,
                kind: TargetEntryKind::File,
                size: 1,
            },
        ];
        assert_eq!(
            target_fingerprint(&entries),
            "a29a3467d9193367751d8c92b0e8fa0acdb42ddbb8eb7f58e3153685d79a9e8a"
        );
    }
}
