//! Fixtures shared by the crate's unit tests. Callers override fields with struct update.

use domain::harness::HarnessId;
use domain::installation::{HarnessTarget, ResourceInstallRoots};
use domain::resource::{
    InvocationPolicy, RepresentationFormat, Resource, ResourceFields, ResourceFile, ResourceKind,
    ResourceOrigin, Scope,
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Fields of a valid resource with one Markdown file, `entrypoint`, holding `content`.
pub fn resource_fields(
    kind: ResourceKind,
    slug: &str,
    entrypoint: &str,
    content: &str,
) -> ResourceFields {
    ResourceFields {
        invocation_policy: InvocationPolicy::default(),
        instruction: None,
        id: crate::test_id("resource-1"),
        name: "Resource".to_owned(),
        slug: crate::test_id(slug),
        description: "A resource.".to_owned(),
        kind,
        version: "1".to_owned(),
        author: "Kitling".to_owned(),
        tags: Vec::new(),
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        updated_at: "2026-01-01T00:00:00Z".to_owned(),
        origin: ResourceOrigin::Created,
        format: if kind == ResourceKind::Skill {
            RepresentationFormat::AgentSkill
        } else {
            RepresentationFormat::PortableMarkdown
        },
        entrypoint_path: entrypoint.to_owned(),
        entrypoint_content: content.to_owned(),
        bundle_digest: crate::test_id("digest"),
        files: vec![ResourceFile {
            relative_path: entrypoint.to_owned(),
            digest: "digest".to_owned(),
            size: u64::try_from(content.len()).unwrap_or(u64::MAX),
            media_type: "text/markdown".to_owned(),
            executable: false,
        }],
        sources: Vec::new(),
    }
}

/// The bundle of `resource`'s entrypoint followed by `extra`.
pub fn bundle(resource: &Resource, extra: &[CanonicalBundleFile]) -> CanonicalBundle {
    let mut files = vec![CanonicalBundleFile {
        relative_path: resource.entrypoint_path.clone(),
        content: resource.entrypoint_content.as_bytes().to_vec(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }];
    files.extend_from_slice(extra);
    CanonicalBundle::from_verified_files(files)
        .unwrap_or_else(|error| panic!("fixture bundle must be valid: {error}"))
}

/// An available user target of `harness` rooted at `root`.
pub fn user_target(harness: HarnessId, root: &str) -> HarnessTarget {
    HarnessTarget {
        id: crate::test_id(format!("{}-user", harness.wire_value())),
        harness,
        scope: Scope::User,
        label: "Target".to_owned(),
        root_path: root.to_owned(),
        install_roots: ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    }
}
