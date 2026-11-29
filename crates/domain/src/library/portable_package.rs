//! Versioned portable package contract.
//!
//! A portable package transfers portable Resource intent between machines. It never carries
//! machine-local state: projects, Harness targets, installation receipts (with their absolute
//! paths), history, Harness observations, ignored native paths, and native source links are
//! excluded by construction rather than by convention.
//!
//! [`PortablePackageV5::decode`] reads version 5, which carries Resources only. Version 6 (the
//! current [`crate::library::CURRENT_PORTABLE_PACKAGE_VERSION`]) adds history and sources; the
//! storage crate, which owns those records, reads it and upgrades a V5 package read here.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    errors::ValidationError,
    library::{LibrarySnapshot, PortablePackageVersion},
    resource::Resource,
};

/// The version [`PortablePackageV5`] reads and writes.
pub const PORTABLE_PACKAGE_V5: u8 = 5;

/// Version 5 of the portable package: portable Resources only.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PortablePackageV5 {
    resources: Vec<Resource>,
}

/// The exact version-5 wire layout. Machine-local keys are always written empty so older
/// readers that require them keep accepting exported packages.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PortablePackageV5Wire {
    schema_version: u8,
    resources: Vec<Resource>,
    projects: Vec<Value>,
    targets: Vec<Value>,
    installations: Vec<Value>,
    history: Vec<Value>,
    harnesses: Vec<Value>,
    #[serde(default)]
    ignored_source_paths: Option<Vec<Value>>,
}

impl PortablePackageV5 {
    /// Builds a package from Resources, removing their machine-local native source links.
    #[must_use]
    pub fn from_resources(resources: impl IntoIterator<Item = Resource>) -> Self {
        Self {
            resources: resources
                .into_iter()
                .map(|mut resource| {
                    resource.clear_sources();
                    resource
                })
                .collect(),
        }
    }

    /// Projects the portable subset of a local Library snapshot.
    #[must_use]
    pub fn from_snapshot(snapshot: &LibrarySnapshot) -> Self {
        Self::from_resources(snapshot.resources.iter().cloned())
    }

    #[must_use]
    pub fn resources(&self) -> &[Resource] {
        &self.resources
    }

    /// Returns the Library state a freshly imported package starts with.
    #[must_use]
    pub fn into_library_snapshot(self) -> LibrarySnapshot {
        LibrarySnapshot {
            schema_version: PortablePackageVersion,
            resources: self.resources,
            projects: Vec::new(),
            targets: Vec::new(),
            installation_receipts: Vec::new(),
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: Some(Vec::new()),
        }
    }

    /// Decodes a package after checking its `schemaVersion`.
    ///
    /// # Errors
    ///
    /// Returns a validation error for an unsupported version or an invalid package body.
    pub fn decode(value: Value) -> Result<Self, ValidationError> {
        let version = value
            .get("schemaVersion")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                ValidationError::new(
                    "Portable package must declare an integer schemaVersion",
                    "schemaVersion",
                )
            })?;
        if version != u64::from(PORTABLE_PACKAGE_V5) {
            return Err(ValidationError::new(
                format!("Portable package schema version {version} is not supported"),
                "schemaVersion",
            ));
        }
        serde_json::from_value(value).map_err(|error| {
            ValidationError::new(
                format!("Portable package version {version} is invalid: {error}"),
                "state",
            )
        })
    }
}

impl Serialize for PortablePackageV5 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        PortablePackageV5Wire {
            schema_version: PORTABLE_PACKAGE_V5,
            resources: self.resources.clone(),
            projects: Vec::new(),
            targets: Vec::new(),
            installations: Vec::new(),
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: Some(Vec::new()),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PortablePackageV5 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = PortablePackageV5Wire::deserialize(deserializer)?;
        if wire.schema_version != PORTABLE_PACKAGE_V5 {
            return Err(serde::de::Error::custom(format!(
                "expected portable package version {PORTABLE_PACKAGE_V5}"
            )));
        }
        for (field, values) in [
            ("projects", &wire.projects),
            ("targets", &wire.targets),
            ("installations", &wire.installations),
            ("history", &wire.history),
            ("harnesses", &wire.harnesses),
        ] {
            if !values.is_empty() {
                return Err(serde::de::Error::custom(format!(
                    "portable package cannot contain machine-local {field}"
                )));
            }
        }
        if wire
            .ignored_source_paths
            .as_ref()
            .is_some_and(|paths| !paths.is_empty())
        {
            return Err(serde::de::Error::custom(
                "portable package cannot contain ignored native source paths",
            ));
        }
        if wire
            .resources
            .iter()
            .any(|resource| !resource.sources.is_empty())
        {
            return Err(serde::de::Error::custom(
                "portable resources cannot contain native source links",
            ));
        }
        Ok(Self {
            resources: wire.resources,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        harness::HarnessId,
        identifiers::{BundleDigest, ResourceId, ResourceSlug, TargetId},
        installation::{
            HarnessTarget, InstallationReceipt, InstallationStatus, ResourceInstallRoots,
        },
        resource::{
            InvocationPolicy, NativeSourceRef, RepresentationFormat, ResourceFields, ResourceFile,
            ResourceKind, ResourceOrigin, Scope, SourceStatus,
        },
    };
    use serde_json::json;

    fn resource_with_source() -> Resource {
        let fields = ResourceFields {
            id: ResourceId::new("resource-1"),
            name: "Review".into(),
            slug: ResourceSlug::from_trusted("review".into()),
            description: String::new(),
            kind: ResourceKind::Skill,
            invocation_policy: InvocationPolicy::default(),
            instruction: None,
            version: "1.0.0".into(),
            author: "You".into(),
            tags: Vec::new(),
            created_at: "2026-08-08T00:00:00Z".into(),
            updated_at: "2026-08-08T00:00:00Z".into(),
            origin: ResourceOrigin::AdoptedFromHarness,
            format: RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".into(),
            entrypoint_content: "Review".into(),
            bundle_digest: BundleDigest::from_trusted("bundle".into()),
            files: vec![ResourceFile {
                relative_path: "SKILL.md".into(),
                digest: "digest".into(),
                size: 6,
                media_type: "text/markdown".into(),
                executable: false,
            }],
            sources: vec![NativeSourceRef {
                id: "source-1".into(),
                harness: HarnessId::Codex,
                scope: Scope::User,
                project_id: None,
                logical_path: ".agents/skills/review".into(),
                real_path: "/Users/someone/.agents/skills/review".into(),
                format: RepresentationFormat::AgentSkill,
                adopted_digest: "adopted".into(),
                delivered_bundle_digest: None,
                status: SourceStatus::InSync,
                ownership: crate::resource::SourceOwnership::Uncommitted,
                approved_digest: None,
                observed_digest: None,
            }],
        };
        Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("fixture Resource must be valid: {error}"))
    }

    fn local_snapshot() -> LibrarySnapshot {
        let target = HarnessTarget {
            id: TargetId::new("codex:user:user"),
            harness: HarnessId::Codex,
            scope: Scope::User,
            label: "Codex".into(),
            root_path: "/Users/someone/.codex".into(),
            install_roots: ResourceInstallRoots::default(),
            project_id: None,
            available: true,
        };
        let receipt = InstallationReceipt {
            id: crate::identifiers::InstallationId::new("receipt-1"),
            resource_id: ResourceId::new("resource-1"),
            target_id: target.id.clone(),
            harness: HarnessId::Codex,
            scope: Scope::User,
            target_label: "Codex".into(),
            absolute_path: "/Users/someone/.codex/skills/review/SKILL.md".into(),
            artifact_root: "/Users/someone/.codex/skills/review".into(),
            digest: "fingerprint".into(),
            files: Vec::new(),
            installed_at: "2026-08-08T00:00:00Z".into(),
            status: InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        };
        LibrarySnapshot {
            schema_version: PortablePackageVersion,
            resources: vec![resource_with_source()],
            projects: Vec::new(),
            targets: vec![target],
            installation_receipts: vec![receipt],
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: Some(vec!["/Users/someone/ignored".into()]),
        }
    }

    fn strings(value: &Value, output: &mut Vec<String>) {
        match value {
            Value::String(text) => output.push(text.clone()),
            Value::Array(values) => values.iter().for_each(|value| strings(value, output)),
            Value::Object(members) => members.values().for_each(|value| strings(value, output)),
            _ => {}
        }
    }

    #[test]
    fn a_package_naming_an_unknown_harness_decodes_and_re_exports_it_unchanged()
    -> Result<(), Box<dyn std::error::Error>> {
        let snapshot = local_snapshot();
        let Some(resource) = snapshot.resources.first() else {
            return Err("fixture has a resource".into());
        };
        let mut value = serde_json::to_value(PortablePackageV5::from_snapshot(&snapshot))?;
        // A newer client wrote an instruction scoped to a Harness this build does not ship.
        value["resources"][0]["kind"] = json!("instruction");
        value["resources"][0]["instruction"] =
            json!({ "harness": "future-harness", "placement": "user" });

        let package = PortablePackageV5::decode(value)?;

        let decoded = package.resources().first().ok_or("decoded resource")?;
        let harness = decoded
            .instruction
            .as_ref()
            .and_then(|instruction| instruction.harness)
            .ok_or("instruction harness")?;
        assert_eq!(harness.wire_value(), "future-harness");
        assert!(!harness.is_built_in());
        assert_eq!(decoded.id, resource.id);
        let reencoded = serde_json::to_value(&package)?;
        assert_eq!(
            reencoded["resources"][0]["instruction"]["harness"],
            "future-harness"
        );
        Ok(())
    }

    #[test]
    fn exported_package_contains_no_machine_local_state() -> Result<(), serde_json::Error> {
        let package = PortablePackageV5::from_snapshot(&local_snapshot());
        let value = serde_json::to_value(&package)?;
        assert_eq!(value["schemaVersion"], 5);
        for field in [
            "projects",
            "targets",
            "installations",
            "history",
            "harnesses",
        ] {
            assert_eq!(value[field], json!([]), "{field}");
        }
        assert_eq!(value["resources"][0]["sources"], json!([]));
        let mut texts = Vec::new();
        strings(&value, &mut texts);
        assert!(texts.iter().all(|text| !text.starts_with('/')), "{texts:?}");
        Ok(())
    }

    #[test]
    fn version_five_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let package = PortablePackageV5::from_snapshot(&local_snapshot());
        let value = serde_json::to_value(&package)?;
        let decoded = PortablePackageV5::decode(value)?;
        assert_eq!(decoded, package);
        assert_eq!(decoded.into_library_snapshot().resources.len(), 1);
        Ok(())
    }

    #[test]
    fn decoding_rejects_machine_local_state_and_unknown_versions() {
        let base = json!({
            "schemaVersion": 5,
            "resources": [],
            "projects": [],
            "targets": [],
            "installations": [],
            "history": [],
            "harnesses": []
        });
        assert!(PortablePackageV5::decode(base.clone()).is_ok());
        let mut with_receipt = base.clone();
        with_receipt["installations"] = json!([{ "absolutePath": "/tmp/x" }]);
        assert!(PortablePackageV5::decode(with_receipt).is_err());
        let mut future = base;
        future["schemaVersion"] = json!(6);
        assert!(PortablePackageV5::decode(future).is_err());
    }
}
