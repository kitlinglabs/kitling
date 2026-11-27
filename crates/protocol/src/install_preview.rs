//! `data` for `install_preview`: the one install preview read model on the wire.
//!
//! Text from the source (description, names, paths, field values, flag details) is untrusted,
//! so every string that came from it passes `domain::trust::remote_text` (or, for the
//! description, which may be long, `visible_text`): control, bidirectional, zero-width, and tag
//! characters are shown as `⟦U+200B⟧`, never passed through. Nothing is rendered as Markdown.

use domain::trust::remote_text;
use domain::{harness::HarnessId, resource::ResourceKind, trust::TrustFlagKind};
use engine::install_preview::{
    FLAGS_ARE_HINTS, HARNESSES_CAN_RUN, InstallDecision, InstallPreview, NO_LICENCE,
    PermissionsAsk, SkippedKind,
};
use serde::{Deserialize, Serialize};

/// Where the install comes from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstallSourceDto {
    Folder {
        path: String,
    },
    /// One member folder of an upstream source, shown by its identity at a commit.
    Upstream {
        address: String,
        commit: String,
    },
}

/// One file the install brings, with its size and mode.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PreviewFileDto {
    pub path: String,
    pub size: u64,
    /// The mode the source gives it: `0755` for an executable, `0644` otherwise.
    pub mode: PreviewFileMode,
    pub digest: String,
}

/// One source entry that is not installed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PreviewSkippedDto {
    pub path: String,
    pub reason: PreviewSkippedReason,
}

/// The mode a previewed file gets, written as its octal permission bits.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum PreviewFileMode {
    #[serde(rename = "0755")]
    Executable,
    #[serde(rename = "0644")]
    Regular,
}

/// Why a source entry is not installed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSkippedReason {
    Link,
    SpecialFile,
    VersionControl,
}

/// One Target that receives the Resource unless skipped.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PreviewTargetDto {
    pub id: String,
    pub harness: HarnessId,
    pub label: String,
}

/// One trust flag. Flags are hints, never a verdict.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TrustFlagDto {
    pub kind: TrustFlagKind,
    pub label: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One capability field a file asks for, with its value.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PermissionDto {
    pub field: String,
    pub value: String,
}

/// What a file's permissions ask for.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PermissionsDto {
    Fields {
        fields: Vec<PermissionDto>,
    },
    /// They cannot be read; without approval the file is not delivered.
    Unreadable,
}

/// One file that needs a decision: answer its `permissions` question in `import`'s `review`
/// (`allow` or `deny`, with `kind` `permissions`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallDecisionDto {
    pub path: String,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<PermissionsDto>,
}

impl From<&InstallDecision> for InstallDecisionDto {
    fn from(decision: &InstallDecision) -> Self {
        Self {
            path: remote_text(&decision.path),
            digest: decision.digest.clone(),
            permissions: decision.permissions.as_ref().map(|ask| match ask {
                PermissionsAsk::Fields(fields) => PermissionsDto::Fields {
                    fields: fields
                        .iter()
                        .map(|permission| PermissionDto {
                            field: permission.field.clone(),
                            value: remote_text(&permission.value),
                        })
                        .collect(),
                },
                PermissionsAsk::Unreadable => PermissionsDto::Unreadable,
            }),
        }
    }
}

/// `data` for `install_preview`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallPreviewDto {
    pub source: InstallSourceDto,
    pub kind: ResourceKind,
    pub name: String,
    /// From the source, with hidden characters shown, cut at [`MAX_DESCRIPTION_CHARS`].
    pub description: String,
    /// The description with invisible characters shown, cut like `description`.
    pub description_shown: String,
    /// The description was longer than [`MAX_DESCRIPTION_CHARS`] and was cut.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub description_truncated: bool,
    pub name_taken: bool,
    /// The digest `import` must carry in `review.digest`.
    pub digest: String,
    pub files: Vec<PreviewFileDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<PreviewSkippedDto>,
    pub targets: Vec<PreviewTargetDto>,
    pub flags: Vec<TrustFlagDto>,
    pub decisions: Vec<InstallDecisionDto>,
    /// The licence the source names, or `No licence`.
    pub licence: String,
    /// `No flags. Flags are hints. Read what you install.`, or the flag count.
    pub summary: String,
    pub notes: Vec<String>,
}

/// Most characters of a description a preview carries on the wire: far more than any harness
/// loads, so a reviewer sees what matters, and a source cannot fill a response with it.
pub const MAX_DESCRIPTION_CHARS: usize = 4_096;

/// `text` with hidden characters shown, cut at [`MAX_DESCRIPTION_CHARS`], and whether it was cut.
fn description_excerpt(text: &str) -> (String, bool) {
    let shown = domain::trust::visible_text(text);
    if shown.chars().count() > MAX_DESCRIPTION_CHARS {
        (shown.chars().take(MAX_DESCRIPTION_CHARS).collect(), true)
    } else {
        (shown, false)
    }
}

impl From<&InstallPreview> for InstallPreviewDto {
    fn from(preview: &InstallPreview) -> Self {
        let (description, description_truncated) = description_excerpt(&preview.description);
        let source = preview.commit.as_ref().map_or_else(
            || InstallSourceDto::Folder {
                path: preview.address.clone(),
            },
            |commit| InstallSourceDto::Upstream {
                address: remote_text(&preview.address),
                commit: commit.clone(),
            },
        );
        Self {
            source,
            kind: preview.kind,
            name: remote_text(&preview.name),
            description_shown: description.clone(),
            description,
            description_truncated,
            name_taken: preview.name_taken,
            digest: preview.bundle_digest.to_string(),
            files: preview
                .files
                .iter()
                .map(|file| PreviewFileDto {
                    path: remote_text(&file.path),
                    size: file.size,
                    mode: if file.executable {
                        PreviewFileMode::Executable
                    } else {
                        PreviewFileMode::Regular
                    },
                    digest: file.digest.clone(),
                })
                .collect(),
            skipped: preview
                .skipped
                .iter()
                .map(|entry| PreviewSkippedDto {
                    path: remote_text(&entry.path),
                    reason: match entry.kind {
                        SkippedKind::Link => PreviewSkippedReason::Link,
                        SkippedKind::SpecialFile => PreviewSkippedReason::SpecialFile,
                        SkippedKind::VersionControl => PreviewSkippedReason::VersionControl,
                    },
                })
                .collect(),
            targets: preview
                .targets
                .iter()
                .map(|target| PreviewTargetDto {
                    id: target.target_id.clone(),
                    harness: target.harness,
                    label: remote_text(&target.label),
                })
                .collect(),
            flags: preview
                .flags
                .iter()
                .map(|flag| TrustFlagDto {
                    kind: flag.kind,
                    label: flag.kind.label().to_owned(),
                    path: remote_text(&flag.path),
                    line: flag.line,
                    detail: flag.detail.as_deref().map(remote_text),
                })
                .collect(),
            decisions: preview
                .decisions
                .iter()
                .map(InstallDecisionDto::from)
                .collect(),
            licence: preview
                .licence
                .as_deref()
                .map_or_else(|| NO_LICENCE.to_owned(), remote_text),
            summary: preview.flag_summary(),
            notes: vec![HARNESSES_CAN_RUN.to_owned(), FLAGS_ARE_HINTS.to_owned()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{
        identifiers::BundleDigest,
        trust::{TrustFlag, TrustFlagKind},
    };
    use engine::install_preview::{Permission, PreviewFile};

    /// Every string that came from the source reaches the wire with bidirectional, zero-width,
    /// and tag characters shown, never passed through.
    #[test]
    fn remote_text_is_sanitised_on_the_wire() -> Result<(), Box<dyn std::error::Error>> {
        let hostile = "a\u{202E}b\u{200B}c\u{E0041}";
        let preview = InstallPreview {
            address: format!("github.com/acme/skills/{hostile}"),
            commit: Some("a".repeat(40)),
            kind: ResourceKind::Skill,
            name: hostile.into(),
            description: hostile.into(),
            name_taken: false,
            linkable: None,
            replaceable: None,
            same_files: false,
            keep_both_slug: None,
            bundle_digest: BundleDigest::try_new(format!("sha256:{}", "0".repeat(64)))?,
            files: vec![PreviewFile {
                path: hostile.into(),
                size: 1,
                executable: false,
                digest: "d".into(),
            }],
            skipped: Vec::new(),
            targets: Vec::new(),
            project_name: None,
            project_id: None,
            flags: vec![TrustFlag {
                kind: TrustFlagKind::HtmlComment,
                path: hostile.into(),
                line: Some(1),
                detail: Some(hostile.into()),
            }],
            decisions: vec![InstallDecision {
                path: hostile.into(),
                digest: "d".into(),
                permissions: Some(PermissionsAsk::Fields(vec![Permission {
                    field: "allowed-tools".into(),
                    value: hostile.into(),
                    entries: vec![hostile.into()],
                }])),
            }],
            licence: Some(hostile.into()),
        };
        let wire = serde_json::to_string(&InstallPreviewDto::from(&preview))?;
        for hidden in ['\u{202E}', '\u{200B}', '\u{E0041}'] {
            assert!(
                !wire.contains(hidden),
                "{hidden:?} reached the wire: {wire}"
            );
        }
        assert!(wire.contains("⟦U+202E⟧"), "{wire}");
        Ok(())
    }

    /// A description longer than any harness loads is cut on the wire and says so; a short one
    /// is carried whole with no flag.
    #[test]
    fn a_long_description_is_cut_and_flagged() -> Result<(), Box<dyn std::error::Error>> {
        let preview = |description: String| -> Result<InstallPreview, Box<dyn std::error::Error>> {
            Ok(InstallPreview {
                address: "/tmp/x".into(),
                commit: None,
                kind: ResourceKind::Skill,
                name: "x".into(),
                description,
                name_taken: false,
                linkable: None,
                replaceable: None,
                same_files: false,
                keep_both_slug: None,
                bundle_digest: BundleDigest::try_new(format!("sha256:{}", "0".repeat(64)))?,
                files: Vec::new(),
                skipped: Vec::new(),
                targets: Vec::new(),
                project_name: None,
                project_id: None,
                flags: Vec::new(),
                decisions: Vec::new(),
                licence: None,
            })
        };
        let long = InstallPreviewDto::from(&preview("x".repeat(MAX_DESCRIPTION_CHARS * 4))?);
        assert_eq!(long.description.chars().count(), MAX_DESCRIPTION_CHARS);
        assert_eq!(long.description_shown, long.description);
        assert!(long.description_truncated);
        let short = InstallPreviewDto::from(&preview("Writes notes.".into())?);
        assert_eq!(short.description, "Writes notes.");
        assert!(!short.description_truncated);
        assert!(!serde_json::to_string(&short)?.contains("description_truncated"));
        Ok(())
    }
}
