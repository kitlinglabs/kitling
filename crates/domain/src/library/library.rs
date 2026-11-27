//! Library snapshots, Projects, history, and the portable package version.

use crate::installation::{ChangeKind, HarnessSummary, HarnessTarget, InstallationReceipt};
use crate::model_support::deserialize_optional_non_null;
use crate::resource::Resource;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_ids: Vec<String>,
}

/// A committed file in a Project's agent folders that differs from what git has: a change the
/// person made through Kitling (or anywhere else) and has yet to commit. Kitling only reads git.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectChange {
    /// The file's path relative to its repository, as git names it.
    pub path: String,
    pub kind: ProjectChangeKind,
}

/// What happened to a committed file.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectChangeKind {
    Changed,
    Deleted,
}

impl Project {
    #[must_use]
    pub fn includes_resource(&self, resource_id: &str) -> bool {
        self.resource_ids
            .iter()
            .any(|candidate| candidate == resource_id)
    }

    pub fn assign_resource(&mut self, resource_id: String) -> bool {
        if self.includes_resource(&resource_id) {
            return false;
        }
        self.resource_ids.push(resource_id);
        true
    }

    pub fn remove_resource(&mut self, resource_id: &str) -> bool {
        let previous_len = self.resource_ids.len();
        self.resource_ids
            .retain(|candidate| candidate != resource_id);
        self.resource_ids.len() != previous_len
    }
}

/// One file the user saw when trusting a Project: its Resource, path, digest, and mode.
///
/// The digest covers bytes only, so the mode is part of what was reviewed: the same bytes made
/// executable are a new script.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewedFile {
    pub resource_id: String,
    pub path: String,
    pub digest: String,
    pub executable: bool,
}

impl ReviewedFile {
    /// The file `file` of the Resource `resource_id`, as a review would record it.
    #[must_use]
    pub fn of(resource_id: &str, file: &crate::resource::ResourceFile) -> Self {
        Self {
            resource_id: resource_id.to_owned(),
            path: file.relative_path.clone(),
            digest: file.digest.clone(),
            executable: file.executable,
        }
    }
}

/// One Project Resource as the user reviewed it before trusting: its identity and bundle digest.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewedResource {
    pub resource_id: String,
    pub bundle_digest: String,
}

/// The user's trust in one Project's harness files, recorded on this machine only.
///
/// A Project with no record is untrusted. Trust never travels in a revision, export, or sync
/// payload: it is a decision about the files on this machine.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTrust {
    pub project_id: String,
    /// Every file of the Project's Resources as it was when the Project was trusted, scripts
    /// and the rest. A script not listed here needs trust again; a listed file needs no
    /// second look.
    pub files: BTreeSet<ReviewedFile>,
}

impl ProjectTrust {
    /// Returns whether `file` (path, digest, and mode) was reviewed when the Project was trusted.
    #[must_use]
    pub fn reviewed(&self, file: &ReviewedFile) -> bool {
        self.files.contains(file)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: String,
    pub resource_id: String,
    pub target_id: String,
    pub action: ChangeKind,
    pub path: String,
    pub timestamp: String,
    pub summary: String,
}

/// The portable package version accepted by [`LibrarySnapshot`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct PortablePackageVersion;

/// The current portable package version. Version 6 added each Resource's history, the sources
/// it follows with their Pins, and the followed marketplaces; version 5 carried Resources only.
pub const CURRENT_PORTABLE_PACKAGE_VERSION: u8 = 6;

impl Serialize for PortablePackageVersion {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(CURRENT_PORTABLE_PACKAGE_VERSION)
    }
}

impl<'de> Deserialize<'de> for PortablePackageVersion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let version = u8::deserialize(deserializer)?;
        if version == CURRENT_PORTABLE_PACKAGE_VERSION {
            Ok(Self)
        } else {
            Err(serde::de::Error::custom(format!(
                "expected portable package version {CURRENT_PORTABLE_PACKAGE_VERSION}"
            )))
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySnapshot {
    pub schema_version: PortablePackageVersion,
    pub resources: Vec<Resource>,
    pub projects: Vec<Project>,
    pub targets: Vec<HarnessTarget>,
    #[serde(rename = "installations")]
    pub installation_receipts: Vec<InstallationReceipt>,
    pub history: Vec<HistoryEntry>,
    pub harnesses: Vec<HarnessSummary>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_non_null"
    )]
    pub ignored_source_paths: Option<Vec<String>>,
}
