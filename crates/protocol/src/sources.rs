//! `data` for `source_list`, `source_status`, `source_check`, and `source_preview`: upstream
//! sources on the wire.
//!
//! A source is shown by its identity (host and owner/repository), never a self-declared name.
//! Member names came from upstream files, so they pass the remote-text sanitiser
//! (`domain::trust::remote_text`) like every other string that came over the network.

use crate::install_preview::InstallPreviewDto;
use domain::upstream::{UpstreamPin, UpstreamSourceKind};
use engine::upstream::{UpstreamInstallPreview, UpstreamMemberStatus, UpstreamSourceStatus};
use serde::{Deserialize, Serialize};

/// One member Resource of a source.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceMemberDto {
    pub resource_id: String,
    /// The Resource's name, sanitised.
    pub name: String,
    /// The member folder inside the source, absent for the source path itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Whether the Library copy differs from the source at its pin; absent when the baseline
    /// cannot be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locally_modified: Option<bool>,
}

impl From<&UpstreamMemberStatus> for SourceMemberDto {
    fn from(member: &UpstreamMemberStatus) -> Self {
        Self {
            resource_id: member.resource_id.to_string(),
            name: domain::trust::remote_text(&member.name),
            path: member
                .upstream_path
                .as_ref()
                .map(|path| domain::trust::remote_text(path.as_str())),
            locally_modified: member.locally_modified,
        }
    }
}

/// The last update check of a source.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceCheckDto {
    pub checked_at_ms: i64,
    /// Sanitised when the check was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// `folder_missing`, `offline`, or `unavailable` when the last check failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    /// The newer pin waiting for review in Kitling, if any (never applied by a check).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_available: Option<UpstreamPin>,
}

/// One upstream source with its pin and members.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceDto {
    pub id: String,
    /// Host and owner/repository, and the path inside it.
    pub identity: String,
    /// `git` with `url`, `path`, and `reference`; `marketplace` with `catalog`, `plugin`, and
    /// `location` (where the plugin's files are read); or `kitling-catalog` with `entry`.
    pub source: UpstreamSourceKind,
    pub pin: UpstreamPin,
    pub members: Vec<SourceMemberDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<SourceCheckDto>,
}

impl From<&UpstreamSourceStatus> for SourceDto {
    fn from(status: &UpstreamSourceStatus) -> Self {
        Self {
            id: status.source.id.to_string(),
            identity: domain::trust::remote_text(&status.identity),
            source: status.source.kind.clone(),
            pin: status.source.pin.clone(),
            members: status.members.iter().map(SourceMemberDto::from).collect(),
            last_check: status.last_check.as_ref().map(|check| SourceCheckDto {
                checked_at_ms: check.checked_at_ms,
                last_error: check.last_error.as_deref().map(domain::trust::remote_text),
                error_kind: check.error_kind.map(|kind| kind.as_str().to_owned()),
                update_available: check.offered_update(&status.source.pin).cloned(),
            }),
        }
    }
}

/// `data` for `source_list`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceListDto {
    pub sources: Vec<SourceDto>,
}

/// One member folder of a previewed source: its install preview, or why it cannot be installed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceMemberPreviewDto {
    /// The member folder inside the source, absent for the source path itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<InstallPreviewDto>,
    /// Why the folder cannot be installed. Sanitised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// `data` for `source_preview`: what installing a git source would do, at the commit its
/// reference resolved to. The install binds to `commit` and `upstream_digest`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourcePreviewDto {
    /// Host and owner/repository, and the path inside it.
    pub identity: String,
    pub source: UpstreamSourceKind,
    pub pin: UpstreamPin,
    pub members: Vec<SourceMemberPreviewDto>,
    /// Links, gitlinks, and version-control folders left out, by path. Sanitised.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

impl SourcePreviewDto {
    /// The wire form of `preview`, with the entries the fetch left out.
    #[must_use]
    pub fn new(preview: &UpstreamInstallPreview, skipped: &[String]) -> Self {
        Self {
            identity: domain::trust::remote_text(&preview.kind.identity()),
            source: preview.kind.clone(),
            pin: preview.pin.clone(),
            members: preview
                .members
                .iter()
                .map(|member| SourceMemberPreviewDto {
                    path: member
                        .upstream_path
                        .as_ref()
                        .map(|path| domain::trust::remote_text(path.as_str())),
                    preview: member.preview.as_ref().ok().map(InstallPreviewDto::from),
                    refused: member
                        .preview
                        .as_ref()
                        .err()
                        .map(|refusal| domain::trust::remote_text(&refusal.to_string())),
                })
                .collect(),
            skipped: skipped
                .iter()
                .map(|path| domain::trust::remote_text(path))
                .collect(),
        }
    }
}
