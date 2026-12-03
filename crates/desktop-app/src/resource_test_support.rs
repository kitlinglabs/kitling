//! Resource fixtures shared by desktop tests.

use domain::identifiers::RevisionId;
use domain::resource::{
    InvocationPolicy, RepresentationFormat, Resource, ResourceFields, ResourceFile, ResourceKind,
    ResourceOrigin,
};
use engine::read_models::ResourceDetail;

/// A valid Agent Skill `id` at head `revision` whose `SKILL.md` entrypoint holds `content`.
///
/// # Panics
///
/// Panics when a fixture identifier is invalid.
#[must_use]
pub fn test_resource_detail(id: &str, revision: &str, content: &str) -> ResourceDetail {
    let digest = format!("bundle-{revision}");
    let resource = Resource::try_from_fields(ResourceFields {
        id: crate::test_id(id),
        name: "Resource".into(),
        slug: crate::test_id("resource"),
        description: "Description".into(),
        kind: ResourceKind::Skill,
        invocation_policy: InvocationPolicy::default(),
        instruction: None,
        version: "1.0.0".into(),
        author: "You".into(),
        tags: Vec::new(),
        created_at: "2026-09-10T00:00:00.000Z".into(),
        updated_at: "2026-09-10T00:00:00.000Z".into(),
        origin: ResourceOrigin::AdoptedFromHarness,
        format: RepresentationFormat::AgentSkill,
        entrypoint_path: "SKILL.md".into(),
        entrypoint_content: content.into(),
        bundle_digest: crate::test_id(digest.clone()),
        files: vec![ResourceFile {
            relative_path: "SKILL.md".into(),
            digest,
            size: content.len() as u64,
            media_type: "text/markdown".into(),
            executable: false,
        }],
        sources: Vec::new(),
    })
    .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    ResourceDetail {
        resource,
        head_revision_id: crate::test_id::<RevisionId>(revision),
        head_origin: None,
        projects: Vec::new(),
        targets: Vec::new(),
        installation_receipts: Vec::new(),
        withheld_by_project: false,
        excluded_target_ids: Vec::new(),
        off: false,
        awaiting_approval: 0,
        declined_permissions: Vec::new(),
        permissions_unreadable: false,
        plugin_provided: Vec::new(),
        plugin_deferred: Vec::new(),
        own_copy_targets: Vec::new(),
        removable_copies: Vec::new(),
        taken_instruction_files: Vec::new(),
        instruction_overrides: Vec::new(),
        taken_copies: Vec::new(),
        recent_saved_copies: Vec::new(),
    }
}
