//! Helpers shared by the harnesses integration tests.

use std::fs;
use std::path::Path;

use domain::{
    harness::HarnessId,
    installation::{HarnessTarget, ResourceInstallRoots},
    resource::{
        RepresentationFormat, Resource, ResourceFields, ResourceFile, ResourceKind, ResourceOrigin,
        Scope,
    },
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};

/// Parses a test literal into a validated identifier, panicking on an invalid fixture.
pub fn test_id<T>(value: impl Into<String>) -> T
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(value.into()).unwrap_or_else(|error| panic!("invalid test identifier: {error}"))
}

/// A portable Resource of `kind` whose only file is its entrypoint holding `content`.
pub fn resource(kind: ResourceKind, slug: &str, content: &str) -> Resource {
    let entrypoint = match kind {
        ResourceKind::Skill => "SKILL.md",
        ResourceKind::Agent => "AGENT.md",
        ResourceKind::Command => "COMMAND.md",
        ResourceKind::Instruction => "INSTRUCTIONS.md",
    };
    let Ok(resource) = Resource::try_from_fields(ResourceFields {
        invocation_policy: domain::resource::InvocationPolicy::default(),
        instruction: None,
        id: test_id(format!("resource-{slug}")),
        name: "Install Safety".to_owned(),
        slug: test_id(slug.to_owned()),
        description: "Verify target install safety.".to_owned(),
        kind,
        version: "1.0.0".to_owned(),
        author: "You".to_owned(),
        tags: vec![],
        created_at: "2026-08-08T00:00:00.000Z".to_owned(),
        updated_at: "2026-08-08T00:00:00.000Z".to_owned(),
        origin: ResourceOrigin::Created,
        format: RepresentationFormat::PortableMarkdown,
        entrypoint_path: entrypoint.to_owned(),
        entrypoint_content: content.to_owned(),
        bundle_digest: test_id("bundle"),
        files: vec![ResourceFile {
            relative_path: entrypoint.to_owned(),
            digest: "bundle".to_owned(),
            size: u64::try_from(content.len()).unwrap_or(u64::MAX),
            media_type: "text/markdown".to_owned(),
            executable: false,
        }],
        sources: vec![],
    }) else {
        panic!("test Resource fields must satisfy domain invariants");
    };
    resource
}

/// The Resource's entrypoint bundle, plus an executable `scripts/check.sh` when `script` is set.
pub fn files(resource: &Resource, script: bool) -> CanonicalBundle {
    let mut result = vec![CanonicalBundleFile {
        relative_path: resource.entrypoint_path.clone(),
        content: resource.entrypoint_content.as_bytes().to_vec(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }];
    if script {
        result.push(CanonicalBundleFile {
            relative_path: "scripts/check.sh".to_owned(),
            content: b"#!/bin/sh\necho safe\n".to_vec(),
            executable: true,
            media_type: "text/plain".to_owned(),
        });
    }
    match CanonicalBundle::from_verified_files(result) {
        Ok(bundle) => bundle,
        Err(error) => panic!("test bundle is valid: {error}"),
    }
}

/// The native user configuration directory of a built-in Harness below `home`.
pub fn native_root_name(harness: HarnessId) -> &'static str {
    match harness {
        HarnessId::ClaudeCode => ".claude",
        HarnessId::Codex => ".codex",
        HarnessId::Cursor => ".cursor",
        HarnessId::OpenCode => ".config/opencode",
        HarnessId::DeepSeek => ".dsh",
        HarnessId::Pi => ".pi/agent",
        HarnessId::Gemini => ".gemini",
        HarnessId::Copilot => ".copilot",
        HarnessId::Cline => ".cline",
        HarnessId::Kiro => ".kiro",
        HarnessId::Amp => ".config/amp",
        HarnessId::Custom(_) => panic!("built-in fixtures only"),
    }
}

/// An available user target for a built-in Harness, creating its native root below `home`.
pub fn target(
    home: &Path,
    harness: HarnessId,
) -> Result<HarnessTarget, Box<dyn std::error::Error>> {
    let root = home.join(native_root_name(harness));
    fs::create_dir_all(&root)?;
    Ok(HarnessTarget {
        id: test_id(format!("{harness:?}:user")),
        harness,
        scope: Scope::User,
        label: format!("{harness:?} · User"),
        root_path: root
            .to_str()
            .ok_or("temporary root is not UTF-8")?
            .to_owned(),
        install_roots: ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    })
}

/// The `fingerprints` a real transaction journal records: the previous tree's and the staged
/// tree's, each read where it sits now and fingerprinted as if it were at `artifact`.
pub fn journal_fingerprints(
    root: &Path,
    previous: &Path,
    stage: &Path,
    artifact: &Path,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let at_artifact = |tree: &Path| -> Result<String, Box<dyn std::error::Error>> {
        let entries = harnesses::filesystem::inspect_artifact(root, tree)?
            .into_iter()
            .map(|mut entry| {
                let relative = Path::new(&entry.path)
                    .strip_prefix(tree)
                    .map_err(|_| format!("{} is outside {}", entry.path, tree.display()))?;
                let path = if relative.as_os_str().is_empty() {
                    artifact.to_path_buf()
                } else {
                    artifact.join(relative)
                };
                entry.path = path.to_string_lossy().into_owned();
                Ok(entry)
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(harnesses::fingerprint::target_fingerprint(&entries))
    };
    Ok(serde_json::json!({
        "previous": at_artifact(previous)?,
        "desired": at_artifact(stage)?,
    }))
}
