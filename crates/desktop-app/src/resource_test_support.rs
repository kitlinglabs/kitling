//! Resource fixtures shared by desktop tests.

use domain::harness::HarnessId;
use domain::identifiers::RevisionId;
use domain::installation::{
    HarnessTarget, InstallationReceipt, InstallationStatus, ResourceInstallRoots,
};
use domain::resource::{
    InvocationPolicy, RepresentationFormat, Resource, ResourceFields, ResourceFile, ResourceKind,
    ResourceOrigin, Scope,
};
use engine::ids::{Generation, LibraryId};
use engine::insights::activity::{ActivityWindow, ResourceInsightSummary};
use engine::queries::ResourcePageRequest;
use engine::read_models::{ResourceDetail, ResourceListEntry, ResourcePage};

/// A Skill list row named, and identified, by `id`: one file and defaults elsewhere. Override
/// fields with struct update.
#[must_use]
pub fn test_list_entry(id: &str) -> ResourceListEntry {
    ResourceListEntry {
        id: crate::test_id(id),
        slug: crate::test_id(id),
        name: id.to_owned(),
        description: String::new(),
        kind: ResourceKind::Skill,
        file_count: 1,
        source_count: 0,
        tags: Vec::new(),
        available_harnesses: Vec::new(),
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary::empty(ActivityWindow::default()),
        head: None,
        off: false,
        origin_summary: None,
        edited_in: None,
    }
}

/// The page answering `request` in Library 1 at the default generation, holding `entries`.
/// Its `total_count` stays the empty page's; set it with struct update.
#[must_use]
pub fn test_resource_page(
    request: &ResourcePageRequest,
    entries: Vec<ResourceListEntry>,
) -> ResourcePage {
    ResourcePage {
        entries,
        ..ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), request)
    }
}

/// An available user-scope Target `id` for `harness`, labelled "User" and rooted at
/// `/installed`.
#[must_use]
pub fn test_target(id: &str, harness: HarnessId) -> HarnessTarget {
    HarnessTarget {
        id: crate::test_id(id),
        harness,
        scope: Scope::User,
        label: "User".into(),
        root_path: "/installed".into(),
        install_roots: ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    }
}

/// Installation `id` of `resource-1` through Target `target-{id}` (user scope, labelled "User"):
/// a copy at `root` whose entrypoint is `root/SKILL.md`.
#[must_use]
pub fn test_receipt(
    id: &str,
    harness: HarnessId,
    root: &str,
    status: InstallationStatus,
) -> InstallationReceipt {
    InstallationReceipt {
        id: crate::test_id(id),
        resource_id: crate::test_id("resource-1"),
        target_id: crate::test_id(format!("target-{id}")),
        harness,
        scope: Scope::User,
        target_label: "User".into(),
        absolute_path: format!("{root}/SKILL.md"),
        artifact_root: root.into(),
        digest: "digest".into(),
        files: Vec::new(),
        installed_at: "2026-09-10T00:00:00.000Z".into(),
        status,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    }
}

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
        plugin_may_load: Vec::new(),
        own_copy_targets: Vec::new(),
        removable_copies: Vec::new(),
        taken_instruction_files: Vec::new(),
        instruction_overrides: Vec::new(),
        taken_copies: Vec::new(),
        recent_saved_copies: Vec::new(),
    }
}
