//! Canonical content identity of a Resource bundle manifest.
//!
//! A digest is `sha256:<64 lowercase hex>` (V1). It hashes a domain-separated, length-prefixed encoding of the manifest entries sorted by the
//!   UTF-8 bytes of their relative paths:
//!
//!   ```text
//!   "kitling-bundle-v1\n"
//!   u64be(entry count)
//!   for each entry in ascending path-byte order:
//!       u64be(len(path))   path bytes
//!       u64be(len(digest)) file digest bytes (the manifest's file digest string, verbatim)
//!       u8 executable      (0 or 1)
//!   ```
//!
//!   File sizes and media types are not part of bundle identity. Paths are unique within a
//!   bundle; the encoding is still total for duplicate paths because ties are ordered by digest
//!   and executable bit.
//!

use sha2::{Digest as _, Sha256};

use crate::digest::finalize_hex;
use crate::{errors::ValidationError, identifiers::BundleDigest, resource::ResourceFile};

/// The `sha256:` prefix shared by versioned content identities.
pub const SHA256_PREFIX: &str = "sha256:";

const BUNDLE_V1_DOMAIN: &[u8] = b"kitling-bundle-v1\n";

/// Returns true when `value` is `sha256:` followed by exactly 64 lowercase hex characters.
#[must_use]
pub fn is_prefixed_sha256(value: &str) -> bool {
    value.strip_prefix(SHA256_PREFIX).is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn sorted_entries(files: &[ResourceFile]) -> Vec<&ResourceFile> {
    let mut entries = files.iter().collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        left.relative_path
            .as_bytes()
            .cmp(right.relative_path.as_bytes())
            .then_with(|| left.digest.as_bytes().cmp(right.digest.as_bytes()))
            .then_with(|| left.executable.cmp(&right.executable))
    });
    entries
}

fn length_prefix(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

/// Computes the V1 canonical bundle digest of a manifest.
#[must_use]
pub fn bundle_digest_v1(files: &[ResourceFile]) -> BundleDigest {
    let mut hasher = Sha256::new();
    hasher.update(BUNDLE_V1_DOMAIN);
    hasher.update((files.len() as u64).to_be_bytes());
    for file in sorted_entries(files) {
        length_prefix(&mut hasher, file.relative_path.as_bytes());
        length_prefix(&mut hasher, file.digest.as_bytes());
        hasher.update([u8::from(file.executable)]);
    }
    BundleDigest::from_trusted(format!("{SHA256_PREFIX}{}", finalize_hex(hasher)))
}

/// Returns whether `stored` is the digest of `files`.
#[must_use]
pub fn bundle_digest_matches(stored: &str, files: &[ResourceFile]) -> bool {
    bundle_digest_v1(files).as_str() == stored
}

impl BundleDigest {
    /// Validates and constructs a bundle digest.
    ///
    /// # Errors
    ///
    /// Returns an error when the value is empty, longer than 512 bytes, contains a NUL byte, or
    /// claims the `sha256:` scheme without exactly 64 lowercase hex characters.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 512
            || value.contains('\0')
            || (value.starts_with(SHA256_PREFIX) && !is_prefixed_sha256(&value))
        {
            return Err(ValidationError::new(
                "BundleDigest is invalid",
                "bundleDigest",
            ));
        }
        Ok(Self::from_trusted(value))
    }

    /// Computes the V1 canonical digest of a manifest.
    #[must_use]
    pub fn of_manifest(files: &[ResourceFile]) -> Self {
        bundle_digest_v1(files)
    }

    /// Returns whether this digest identifies `files`.
    #[must_use]
    pub fn matches_manifest(&self, files: &[ResourceFile]) -> bool {
        bundle_digest_matches(self.as_str(), files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, digest: &str, executable: bool) -> ResourceFile {
        ResourceFile {
            relative_path: path.into(),
            digest: digest.into(),
            size: 1,
            media_type: "text/plain".into(),
            executable,
        }
    }

    fn fixture() -> Vec<ResourceFile> {
        vec![
            file(
                "scripts/run.sh",
                "2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae",
                true,
            ),
            file(
                "SKILL.md",
                "fcde2b2edba56bf408601fb721fe9b5c338d10ee429ea04fae5511b68fbf8fb9",
                false,
            ),
        ]
    }

    #[test]
    fn v1_golden_vectors_are_stable() {
        assert_eq!(
            bundle_digest_v1(&fixture()).as_str(),
            "sha256:7da2ee47015a06a68905d3615f4da0c0fcce4ac280e6f14c563831a369ed166b"
        );
        assert_eq!(
            bundle_digest_v1(&[]).as_str(),
            "sha256:25473072f895a106f4f052e59dee6db974179e6a5997314e303435742c7f45bc"
        );
    }

    #[test]
    fn v1_ignores_input_order_size_and_media_type_but_not_bits() {
        let mut reordered = fixture();
        reordered.reverse();
        reordered[0].size = 99;
        reordered[0].media_type = "application/x-sh".into();
        assert_eq!(bundle_digest_v1(&reordered), bundle_digest_v1(&fixture()));

        let mut flipped = fixture();
        flipped[0].executable = false;
        assert_ne!(bundle_digest_v1(&flipped), bundle_digest_v1(&fixture()));
    }

    #[test]
    fn v1_length_prefixes_prevent_path_digest_ambiguity() {
        let left = [file("ab", "c", false)];
        let right = [file("a", "bc", false)];
        assert_ne!(bundle_digest_v1(&left), bundle_digest_v1(&right));
    }

    #[test]
    fn a_digest_matches_only_its_own_manifest() {
        let files = fixture();
        let digest = BundleDigest::of_manifest(&files);
        assert!(digest.matches_manifest(&files));
        assert!(!digest.matches_manifest(&files[..1]));
    }

    #[test]
    fn prefixed_digests_must_be_well_formed() {
        assert!(BundleDigest::try_new("sha256:bundle").is_err());
        assert!(BundleDigest::try_new(format!("sha256:{}", "A".repeat(64))).is_err());
        assert!(BundleDigest::try_new(format!("sha256:{}", "a".repeat(64))).is_ok());
        assert!(BundleDigest::try_new("legacy-opaque").is_ok());
    }
}
