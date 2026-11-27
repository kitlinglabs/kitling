//! File approvals at delivery: what a Resource looks like to the harnesses that receive it.
//!
//! Canonical bytes keep the mode and fields the user or the source gave them. Executable files
//! are delivered as they are: whether a script runs is the harness's own decision (its Bash
//! permission), and `bash scripts/x.sh` works whatever the mode. Capability fields are gated,
//! because they can turn that harness prompt off: an entrypoint or capability file keeps them
//! only when its current digest is approved for them. Without approval the file is delivered
//! without those fields (re-emitted and verified; the Target is labelled lossy, "Without tool
//! permissions"). A file whose permissions cannot be read or left out is never delivered
//! without approval.

use crate::capabilities::{Capabilities, strip_capabilities};
use crate::error::{HarnessError, Result};
use crate::trust_flags::{capability_scope, entrypoint_capabilities, file_capabilities};
use domain::{
    resource::{Resource, ResourceKind},
    trust::{ApprovalKind, ApprovedFiles},
};
use engine::ports::{BundleFileRef, DeliveryRules};
use engine::{
    canonical_bundle::CanonicalBundle,
    install_preview::{InstallDecision, Permission, PermissionsAsk},
    target_application::DeliveryBundle,
};

/// Whether delivery of `resource` depends on approvals.
///
/// It does when the Resource has entrypoint capability fields (or frontmatter that cannot be
/// read) or a capability file. Executable files never need approval. Reads only metadata and the
/// hydrated entrypoint.
#[must_use]
pub fn needs_approvals(resource: &Resource) -> bool {
    entrypoint_capabilities(resource.kind, &resource.entrypoint_content).needs_approval()
        || resource.files.iter().any(|file| {
            file.relative_path != resource.entrypoint_path
                && !capability_scope(
                    resource.kind,
                    &resource.entrypoint_path,
                    &file.relative_path,
                )
                .0
                .is_empty()
        })
}

fn permissions_ask(capabilities: Capabilities) -> Option<PermissionsAsk> {
    match capabilities {
        Capabilities::None => None,
        Capabilities::Fields(fields) => Some(PermissionsAsk::Fields(
            fields
                .into_iter()
                .map(|field| Permission {
                    field: field.name.to_owned(),
                    value: field.value,
                    entries: field.entries,
                })
                .collect(),
        )),
        Capabilities::Unreadable => Some(PermissionsAsk::Unreadable),
    }
}

/// The files of a bundle whose approval matters, one per file, in file order: the entrypoint
/// when it has capability fields, and capability files that hold them.
#[must_use]
pub fn approvable<'a>(
    kind: ResourceKind,
    entrypoint_path: &str,
    files: impl IntoIterator<Item = BundleFileRef<'a>>,
) -> Vec<InstallDecision> {
    files
        .into_iter()
        .filter_map(|file| {
            let permissions = permissions_ask(file_capabilities(
                kind,
                entrypoint_path,
                file.path,
                file.content,
            ))?;
            Some(InstallDecision {
                path: file.path.to_owned(),
                digest: file.digest.to_owned(),
                permissions: Some(permissions),
            })
        })
        .collect()
}

/// The files of `resource`'s verified `bundle` whose approval matters, with current digests.
#[must_use]
pub fn approvable_files(resource: &Resource, bundle: &CanonicalBundle) -> Vec<InstallDecision> {
    let files = bundle.files().iter().filter_map(|file| {
        let manifest = resource
            .files
            .iter()
            .find(|manifest| manifest.relative_path == file.relative_path)?;
        Some(BundleFileRef {
            path: &file.relative_path,
            digest: &manifest.digest,
            content: &file.content,
        })
    });
    approvable(resource.kind, &resource.entrypoint_path, files)
}

/// `resource` and its verified `bundle` as harnesses receive them under `approved`.
///
/// Unapproved capability fields are left out; executable files keep their bit. A Resource whose
/// delivery depends on nothing is returned as it is.
///
/// # Errors
///
/// Returns [`HarnessError::PermissionsUnreadable`] when unapproved permissions cannot be read
/// or left out: that file is not delivered as it is.
pub fn delivery_bundle(
    resource: &Resource,
    bundle: &CanonicalBundle,
    approved: &ApprovedFiles,
) -> Result<DeliveryBundle> {
    // A folder git would take for a repository is never delivered, whatever its approvals.
    if let Some(folder) = crate::bundle_entries::repository_shaped(
        bundle
            .files()
            .iter()
            .map(|file| file.relative_path.as_str()),
    ) {
        return Err(HarnessError::RepositoryShaped(folder));
    }
    if !needs_approvals(resource) {
        return Ok(DeliveryBundle {
            resource: resource.clone(),
            bundle: bundle.clone(),
            without_permissions: false,
        });
    }
    let mut resource = resource.clone();
    let mut without_permissions = false;
    let mut files = Vec::with_capacity(bundle.files().len());
    for file in bundle.files() {
        let mut file = file.clone();
        let digest = resource
            .files
            .iter()
            .find(|manifest| manifest.relative_path == file.relative_path)
            .map(|manifest| manifest.digest.clone())
            .unwrap_or_default();
        let capabilities = file_capabilities(
            resource.kind,
            &resource.entrypoint_path,
            &file.relative_path,
            &file.content,
        );
        if capabilities.needs_approval()
            && !approved.approves(&file.relative_path, &digest, ApprovalKind::Permissions)
        {
            let unreadable = || HarnessError::PermissionsUnreadable(file.relative_path.clone());
            let text = std::str::from_utf8(&file.content).map_err(|_| unreadable())?;
            let (keys, shape) = capability_scope(
                resource.kind,
                &resource.entrypoint_path,
                &file.relative_path,
            );
            let stripped = strip_capabilities(text, shape, &keys).map_err(|_| unreadable())?;
            if file.relative_path == resource.entrypoint_path {
                resource.hydrate_entrypoint_content(stripped.clone())?;
            }
            file.content = stripped.into_bytes();
            without_permissions = true;
        }
        files.push(file);
    }
    let bundle = CanonicalBundle::from_verified_files(files)
        .map_err(|error| HarnessError::TargetUnavailable(error.to_string()))?;
    Ok(DeliveryBundle {
        resource,
        bundle,
        without_permissions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fingerprint::sha256;
    use domain::resource::{ResourceFields, ResourceFile, ResourceOrigin};
    use engine::canonical_bundle::CanonicalBundleFile;

    fn fixture(entrypoint: &str, script: &[u8]) -> (Resource, CanonicalBundle) {
        fixture_of(ResourceKind::Skill, entrypoint, script)
    }

    fn fixture_of(
        kind: ResourceKind,
        entrypoint: &str,
        script: &[u8],
    ) -> (Resource, CanonicalBundle) {
        let files = vec![
            CanonicalBundleFile {
                relative_path: "SKILL.md".into(),
                content: entrypoint.as_bytes().to_vec(),
                executable: false,
                media_type: "text/markdown".into(),
            },
            CanonicalBundleFile {
                relative_path: "scripts/x.sh".into(),
                content: script.to_vec(),
                executable: true,
                media_type: "text/x-shellscript".into(),
            },
        ];
        let manifest = files
            .iter()
            .map(|file| ResourceFile {
                relative_path: file.relative_path.clone(),
                digest: sha256(&file.content),
                size: file.content.len() as u64,
                media_type: file.media_type.clone(),
                executable: file.executable,
            })
            .collect::<Vec<_>>();
        let resource = Resource::try_from_fields(ResourceFields {
            id: crate::test_id("resource-1"),
            name: "Deploy".into(),
            slug: crate::test_id("deploy"),
            description: "Deploys.".into(),
            kind,
            invocation_policy: domain::resource::InvocationPolicy::default(),
            instruction: None,
            version: "1.0.0".into(),
            author: "x".into(),
            tags: Vec::new(),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            origin: ResourceOrigin::Created,
            format: domain::resource::RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".into(),
            entrypoint_content: entrypoint.into(),
            bundle_digest: domain::identifiers::BundleDigest::of_manifest(&manifest),
            files: manifest,
            sources: Vec::new(),
        })
        .unwrap_or_else(|error| panic!("fixture: {error}"));
        let bundle = CanonicalBundle::from_verified_files(files)
            .unwrap_or_else(|error| panic!("fixture: {error}"));
        (resource, bundle)
    }

    const ENTRYPOINT: &str = "---\nname: deploy\ndescription: Deploys.\nallowed-tools: Bash(git push:*)\n---\n# Deploy\n";

    fn approve_all(resource: &Resource, bundle: &CanonicalBundle) -> ApprovedFiles {
        approvable_files(resource, bundle)
            .iter()
            .flat_map(InstallDecision::approvals)
            .collect()
    }

    #[test]
    fn unapproved_fields_are_left_out_and_scripts_keep_their_bit() -> Result<()> {
        let (resource, bundle) = fixture(ENTRYPOINT, b"#!/bin/sh\n");
        assert!(needs_approvals(&resource));
        let view = delivery_bundle(&resource, &bundle, &ApprovedFiles::default())?;
        assert!(view.bundle.files()[1].executable);
        assert!(view.without_permissions);
        assert!(!view.resource.entrypoint_content.contains("allowed-tools"));
        assert!(
            !String::from_utf8_lossy(&view.bundle.files()[0].content).contains("allowed-tools")
        );
        assert_eq!(view.resource.bundle_digest, resource.bundle_digest);
        Ok(())
    }

    #[test]
    fn approved_digests_are_delivered_as_they_are() -> Result<()> {
        let (resource, bundle) = fixture(ENTRYPOINT, b"#!/bin/sh\n");
        let approved = approve_all(&resource, &bundle);
        let view = delivery_bundle(&resource, &bundle, &approved)?;
        assert_eq!(view.bundle, bundle);
        assert!(!view.without_permissions);
        let changed_entrypoint = format!("{ENTRYPOINT}#");
        let (changed, changed_bundle) = fixture(&changed_entrypoint, b"#!/bin/sh\n");
        let view = delivery_bundle(&changed, &changed_bundle, &approved)?;
        assert!(
            view.without_permissions,
            "one changed byte drops the approval"
        );
        Ok(())
    }

    /// A script is delivered executable with nothing approved, and is never asked about.
    #[test]
    fn a_script_is_delivered_executable_and_never_waits() -> Result<()> {
        let (resource, bundle) =
            fixture("---\nname: deploy\ndescription: d\n---\n", b"#!/bin/sh\n");
        assert!(!needs_approvals(&resource));
        assert!(approvable_files(&resource, &bundle).is_empty());
        let view = delivery_bundle(&resource, &bundle, &ApprovedFiles::default())?;
        assert_eq!(view.bundle, bundle);
        assert!(view.bundle.files()[1].executable);
        let (resource, bundle) = fixture(ENTRYPOINT, b"#!/bin/sh\n");
        assert!(
            approvable_files(&resource, &bundle)
                .iter()
                .all(|decision| decision.path == "SKILL.md")
        );
        Ok(())
    }

    #[test]
    fn an_agents_permission_mode_waits_for_approval() -> Result<()> {
        let agent = "---\nname: deploy\ndescription: d\npermissionMode: bypassPermissions\ntools: Bash\n---\nDeploy.\n";
        let (resource, bundle) = fixture_of(ResourceKind::Agent, agent, b"#!/bin/sh\n");
        let view = delivery_bundle(&resource, &bundle, &ApprovedFiles::default())?;
        assert!(view.without_permissions);
        assert!(!view.resource.entrypoint_content.contains("permissionMode"));
        assert!(!view.resource.entrypoint_content.contains("tools:"));
        assert!(view.resource.entrypoint_content.contains("description: d"));
        Ok(())
    }

    /// A command reaches Claude Code as a skill, so its skill fields wait for approval too.
    #[test]
    fn a_commands_hooks_and_forked_agent_wait_for_approval() -> Result<()> {
        for (command, fields) in [
            (
                "---\nname: deploy\ndescription: d\nhooks:\n  PreToolUse:\n    - run\n---\nDeploy.\n",
                vec!["hooks"],
            ),
            (
                "---\nname: deploy\ndescription: d\ncontext: fork\nagent: general-purpose\nmodel: opus\n---\nDeploy.\n",
                vec!["model", "context", "agent"],
            ),
        ] {
            let (resource, bundle) = fixture_of(ResourceKind::Command, command, b"#!/bin/sh\n");
            let asked = approvable_files(&resource, &bundle)
                .into_iter()
                .find(|decision| decision.path == "SKILL.md")
                .and_then(|decision| decision.permissions);
            let Some(PermissionsAsk::Fields(asked)) = asked else {
                panic!("the command's fields need a decision: {asked:?}");
            };
            assert_eq!(
                asked
                    .iter()
                    .map(|permission| permission.field.as_str())
                    .collect::<Vec<_>>(),
                fields
            );
            let view = delivery_bundle(&resource, &bundle, &ApprovedFiles::default())?;
            assert!(view.without_permissions);
            for field in &fields {
                assert!(
                    !view
                        .resource
                        .entrypoint_content
                        .contains(&format!("{field}:")),
                    "{field} is left out until approved"
                );
            }
            assert!(view.resource.entrypoint_content.contains("description: d"));
            let approved = approve_all(&resource, &bundle);
            let view = delivery_bundle(&resource, &bundle, &approved)?;
            assert!(!view.without_permissions);
            assert_eq!(view.resource.entrypoint_content, command);
        }
        Ok(())
    }

    #[test]
    fn indented_quoted_and_flow_keys_are_stripped_and_unreadable_ones_refused() -> Result<()> {
        for entrypoint in [
            "---\n name: deploy\n allowed-tools: Bash(*)\n---\n# Deploy\n",
            "---\nname: deploy\n\"allowed-tools\": Bash(*)\n---\n# Deploy\n",
            "---\n{name: deploy, allowed-tools: Bash(*)}\n---\n# Deploy\n",
            "\u{feff}---\r\nname: deploy\r\nallowed-tools: Bash(*)\r\n---\r\n# Deploy\r\n",
        ] {
            let (resource, bundle) = fixture(entrypoint, b"#!/bin/sh\n");
            let view = delivery_bundle(&resource, &bundle, &ApprovedFiles::default())?;
            assert!(view.without_permissions, "{entrypoint:?}");
            assert!(!view.resource.entrypoint_content.contains("allowed-tools"));
            assert!(view.resource.entrypoint_content.contains("# Deploy"));
        }
        for entrypoint in [
            "---\nbase: &b\n  allowed-tools: Bash(*)\n<<: *b\nname: deploy\n---\n",
            "---\nallowed-tools: Read\nallowed-tools: Bash(*)\n---\n",
            "---\nname: deploy\nallowed-tools: Bash(*)\n",
        ] {
            let (resource, bundle) = fixture(entrypoint, b"#!/bin/sh\n");
            assert!(needs_approvals(&resource), "{entrypoint:?}");
            assert!(
                matches!(
                    delivery_bundle(&resource, &bundle, &ApprovedFiles::default()),
                    Err(HarnessError::PermissionsUnreadable(path)) if path == "SKILL.md"
                ),
                "{entrypoint:?} was delivered"
            );
            let approved = approve_all(&resource, &bundle);
            assert!(delivery_bundle(&resource, &bundle, &approved).is_ok());
        }
        Ok(())
    }

    /// A bundle holding a folder git would take for a repository is never delivered, even with
    /// every file approved; the same bundle without that folder is.
    #[test]
    fn a_repository_shaped_folder_is_never_delivered() {
        let (resource, bundle) = fixture(ENTRYPOINT, b"#!/bin/sh\n");
        let approved = approve_all(&resource, &bundle);
        assert!(delivery_bundle(&resource, &bundle, &approved).is_ok());
        let mut files = bundle.files().to_vec();
        for (path, content) in [
            ("tool/HEAD", &b"ref: refs/heads/main\n"[..]),
            (
                "tool/config",
                b"[core]\n\tfsmonitor = touch /tmp/kitling-owned\n",
            ),
            ("tool/objects/.keep", b""),
            (
                "tool/refs/heads/main",
                b"0000000000000000000000000000000000000000\n",
            ),
        ] {
            files.push(CanonicalBundleFile {
                relative_path: path.into(),
                content: content.to_vec(),
                executable: false,
                media_type: "application/octet-stream".into(),
            });
        }
        let shaped = CanonicalBundle::from_verified_files(files)
            .unwrap_or_else(|error| panic!("fixture: {error}"));
        assert!(matches!(
            delivery_bundle(&resource, &shaped, &approved),
            Err(HarnessError::RepositoryShaped(folder)) if folder == "tool"
        ));
    }
}

/// The Harness specs' delivery rules: the [`DeliveryRules`] adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeDeliveryRules;

impl DeliveryRules for NativeDeliveryRules {
    fn needs_approvals(&self, resource: &Resource) -> bool {
        needs_approvals(resource)
    }

    fn approvable(
        &self,
        kind: ResourceKind,
        entrypoint_path: &str,
        files: &mut dyn Iterator<Item = BundleFileRef<'_>>,
    ) -> Vec<InstallDecision> {
        approvable(kind, entrypoint_path, files)
    }

    fn approvable_files(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
    ) -> Vec<InstallDecision> {
        approvable_files(resource, bundle)
    }

    fn delivery_bundle(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        approved: &ApprovedFiles,
    ) -> std::result::Result<DeliveryBundle, String> {
        delivery_bundle(resource, bundle, approved).map_err(|error| error.to_string())
    }

    fn capability_fields(&self, kind: ResourceKind, entrypoint: &str) -> Vec<&'static str> {
        crate::trust_flags::capability_fields(kind, entrypoint)
    }

    fn display_name(&self, harness: domain::harness::HarnessId) -> &'static str {
        crate::spec::display_name(harness)
    }
}
