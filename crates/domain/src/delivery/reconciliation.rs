use std::collections::HashMap;

use crate::{installation::InstallationReceipt, resource::ResourceFile};

/// Whether `manifest` holds exactly the files Kitling installed under `receipt`.
///
/// The same files at the same paths, with the same digests and executable bits: a harness that reads another Harness's folder sees
/// those bytes as a native copy, but they are Kitling's own delivery, not the user's.
#[must_use]
pub fn receipt_holds_manifest(receipt: &InstallationReceipt, manifest: &[ResourceFile]) -> bool {
    if manifest.is_empty() || receipt.files.len() != manifest.len() {
        return false;
    }
    let installed: HashMap<&str, (&str, bool)> = receipt
        .files
        .iter()
        .map(|file| {
            (
                file.relative_path.as_str(),
                (file.digest.as_str(), file.executable),
            )
        })
        .collect();
    manifest.iter().all(|file| {
        installed.get(file.relative_path.as_str()) == Some(&(file.digest.as_str(), file.executable))
    })
}

/// Compares the content identity represented by two bundle manifests.
///
/// File paths, content digests, and executable bits are the stable identity; ordering, file
/// size, and media type are not. This is the compatibility comparison for legacy (unprefixed)
/// bundle digests, which historically had more than one path-ordering implementation across
/// runtimes. New digests use the single canonical `sha256:` scheme in [`crate::bundle_digest`],
/// which encodes exactly the same identity fields.
#[must_use]
pub fn bundle_manifests_match(left: &[ResourceFile], right: &[ResourceFile]) -> bool {
    if left.len() != right.len() {
        return false;
    }

    let mut left = left.iter().collect::<Vec<_>>();
    let mut right = right.iter().collect::<Vec<_>>();
    left.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    right.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

    left.iter()
        .zip(right.iter())
        .all(|(left, right)| left.relative_path == right.relative_path && left.same_content(right))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(relative_path: &str, digest: &str, executable: bool, media_type: &str) -> ResourceFile {
        ResourceFile {
            relative_path: relative_path.into(),
            digest: digest.into(),
            size: 10,
            media_type: media_type.into(),
            executable,
        }
    }

    #[test]
    fn exact_manifests_are_authoritative_when_bundle_digest_ordering_differs() {
        let canonical_files = vec![
            file("SKILL.md", "entrypoint", false, "text/markdown"),
            file("assets/guide.md", "guide", false, "text/markdown"),
        ];
        let mut equivalent_asset = canonical_files[1].clone();
        equivalent_asset.size = 999;
        equivalent_asset.media_type = "application/octet-stream".into();
        let candidate_files = vec![equivalent_asset, canonical_files[0].clone()];

        assert!(bundle_manifests_match(&candidate_files, &canonical_files));
    }

    #[test]
    fn receipt_holds_only_the_exact_delivered_file_set()
    -> Result<(), crate::errors::ValidationError> {
        let receipt_file = |relative: &str, digest: &str| crate::installation::ReceiptFile {
            relative_path: relative.into(),
            absolute_path: format!("/home/.agents/skills/review/{relative}"),
            digest: digest.into(),
            executable: false,
        };
        let receipt = InstallationReceipt {
            id: crate::identifiers::InstallationId::try_new("installation-1")?,
            resource_id: crate::identifiers::ResourceId::try_new("resource-1")?,
            target_id: crate::identifiers::TargetId::try_new("target-1")?,
            harness: crate::harness::HarnessId::Codex,
            scope: crate::resource::Scope::User,
            target_label: "User".into(),
            absolute_path: "/home/.agents/skills/review".into(),
            artifact_root: "/home/.agents/skills/review".into(),
            digest: "digest".into(),
            files: vec![
                receipt_file("SKILL.md", "entry"),
                receipt_file("agents/openai.yaml", "yaml"),
            ],
            installed_at: "2026-09-10T00:00:00.000Z".into(),
            status: crate::installation::InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        };
        let delivered = vec![
            file("agents/openai.yaml", "yaml", false, "text/yaml"),
            file("SKILL.md", "entry", false, "text/markdown"),
        ];
        let edited = vec![
            file("agents/openai.yaml", "yaml", false, "text/yaml"),
            file("SKILL.md", "edited", false, "text/markdown"),
        ];
        let renamed = vec![
            file("agents/openai.yaml", "yaml", false, "text/yaml"),
            file("README.md", "entry", false, "text/markdown"),
        ];

        assert!(receipt_holds_manifest(&receipt, &delivered));
        assert!(!receipt_holds_manifest(&receipt, &edited), "an edited file");
        assert!(
            !receipt_holds_manifest(&receipt, &delivered[..1]),
            "a missing file"
        );
        assert!(
            !receipt_holds_manifest(&receipt, &renamed),
            "a renamed file"
        );
        let moved = vec![
            file("openai.yaml", "yaml", false, "text/yaml"),
            file("SKILL.md", "entry", false, "text/markdown"),
        ];
        assert!(
            !receipt_holds_manifest(&receipt, &moved),
            "a file moved out of its folder"
        );
        let runnable = vec![
            file("agents/openai.yaml", "yaml", true, "text/yaml"),
            file("SKILL.md", "entry", false, "text/markdown"),
        ];
        assert!(
            !receipt_holds_manifest(&receipt, &runnable),
            "a file made executable"
        );
        Ok(())
    }
}
