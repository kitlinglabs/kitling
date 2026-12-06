use crate::discovery::DiscoveryStatus;
use crate::draft::ResourceDraft;
use crate::errors::{ConflictError, ValidationError};
use crate::harness::HarnessId;
use crate::identifiers::{
    BundleDigest, DraftGeneration, DraftId, ResourceId, ResourceSlug, RevisionId,
};
use crate::installation::HarnessTarget;
use crate::library::{CURRENT_PORTABLE_PACKAGE_VERSION, LibrarySnapshot, PortablePackageVersion};
use crate::lineage::{AuthoredDigest, Precondition, RevisionParents};
use crate::resource::{
    InstructionConfig, InvocationPolicy, InvocationSetting, NativeSourceRef, RepresentationFormat,
    Resource, ResourceFields, ResourceFile, ResourceKind, ResourceOrigin, Scope, SourceStatus,
    SourceTracking, slugify,
};

use serde_json::json;

fn resource() -> Resource {
    let Ok(resource) = Resource::try_from_fields(ResourceFields {
        invocation_policy: InvocationPolicy::default(),
        instruction: None,
        id: ResourceId::new("resource-1"),
        name: "Review".into(),
        slug: ResourceSlug::new("review"),
        description: "Review changes".into(),
        kind: ResourceKind::Skill,
        version: "1.0.0".into(),
        author: "You".into(),
        tags: vec!["quality".into()],
        created_at: "2026-08-08T00:00:00.000Z".into(),
        updated_at: "2026-08-08T00:00:00.000Z".into(),
        origin: ResourceOrigin::AdoptedFromHarness,
        format: RepresentationFormat::AgentSkill,
        entrypoint_path: "SKILL.md".into(),
        entrypoint_content: "Review changes".into(),
        bundle_digest: BundleDigest::new("bundle"),
        files: vec![ResourceFile {
            relative_path: "SKILL.md".into(),
            digest: "bundle".into(),
            size: 14,
            media_type: "text/markdown".into(),
            executable: false,
        }],
        sources: vec![],
    }) else {
        panic!("test Resource fields must satisfy domain invariants");
    };
    resource
}

fn resource_draft(generation: u64) -> Result<ResourceDraft, ValidationError> {
    ResourceDraft::try_new(
        DraftId::try_new("draft:resource-1")?,
        ResourceId::try_new("resource-1")?,
        Some(RevisionId::try_new("revision-1")?),
        BundleDigest::try_new("base-digest")?,
        ResourceKind::Skill,
        String::new(),
        "In-progress description".into(),
        vec!["editing".into()],
        String::new(),
        DraftGeneration::try_new(generation)?,
        "2026-08-23T10:00:00Z".into(),
    )
}

#[test]
fn resource_draft_round_trips_incomplete_but_bounded_editor_state()
-> Result<(), Box<dyn std::error::Error>> {
    let draft = resource_draft(7)?;
    assert_eq!(draft.name(), "");
    assert_eq!(draft.content(), "");
    assert_eq!(draft.generation().value(), 7);
    assert_eq!(
        draft.base_revision_id().map(RevisionId::as_str),
        Some("revision-1")
    );

    let encoded = serde_json::to_value(&draft)?;
    assert_eq!(encoded["generation"], 7);
    assert_eq!(serde_json::from_value::<ResourceDraft>(encoded)?, draft);
    Ok(())
}

#[test]
fn resource_draft_policy_round_trip_distinguishes_legacy_from_explicit_default()
-> Result<(), Box<dyn std::error::Error>> {
    let legacy = resource_draft(1)?;
    let encoded = serde_json::to_value(&legacy)?;
    assert!(encoded.get("invocationPolicy").is_none());
    assert_eq!(
        serde_json::from_value::<ResourceDraft>(encoded)?.invocation_policy(),
        None
    );
    for policy in [
        InvocationPolicy::default(),
        InvocationPolicy {
            allow_model_invocation: true,
            user: InvocationSetting::Deny,
        },
    ] {
        let draft = legacy.clone().with_invocation_policy(policy);
        let restored: ResourceDraft = serde_json::from_str(&serde_json::to_string(&draft)?)?;
        assert_eq!(restored, draft);
        assert_eq!(restored.invocation_policy(), Some(policy));
    }
    Ok(())
}

#[test]
fn resource_draft_rejects_unsafe_or_unbounded_editor_state()
-> Result<(), Box<dyn std::error::Error>> {
    #[derive(Clone)]
    struct Editor {
        name: String,
        description: String,
        content: String,
        updated_at: String,
    }

    let draft_id = DraftId::try_new("draft:resource-1")?;
    let resource_id = ResourceId::try_new("resource-1")?;
    let digest = BundleDigest::try_new("base-digest")?;
    let generation = DraftGeneration::try_new(1)?;
    let build = |editor: Editor| {
        ResourceDraft::try_new(
            draft_id.clone(),
            resource_id.clone(),
            None,
            digest.clone(),
            ResourceKind::Skill,
            editor.name,
            editor.description,
            Vec::new(),
            editor.content,
            generation,
            editor.updated_at,
        )
    };
    let valid = Editor {
        name: "Review".into(),
        description: String::new(),
        content: "# Review".into(),
        updated_at: "2026-08-23T10:00:00Z".into(),
    };
    assert!(build(valid.clone()).is_ok());

    // One violation per row, so each rule is proven on its own.
    let case = |field: &'static str, violate: fn(&mut Editor)| {
        let mut editor = valid.clone();
        violate(&mut editor);
        (field, editor)
    };
    let cases = [
        case("name", |e| {
            e.name = "x".repeat(ResourceDraft::MAX_NAME_BYTES + 1);
        }),
        case("name", |e| e.name = "contains\0nul".into()),
        case("description", |e| {
            e.description = "x".repeat(ResourceDraft::MAX_DESCRIPTION_BYTES + 1);
        }),
        case("description", |e| e.description = "contains\0nul".into()),
        case("content", |e| {
            e.content = "x".repeat(ResourceDraft::MAX_CONTENT_BYTES + 1);
        }),
        case("content", |e| e.content = "contains\0nul".into()),
        case("updatedAt", |e| e.updated_at = " ".into()),
        case("updatedAt", |e| {
            e.updated_at = "x".repeat(ResourceDraft::MAX_TIMESTAMP_BYTES + 1);
        }),
        case("updatedAt", |e| e.updated_at = "2026-08-23\0".into()),
    ];
    for (field, editor) in cases {
        let Err(error) = build(editor) else {
            panic!("a {field} violation must be rejected");
        };
        assert_eq!(error.field, field);
    }
    assert_eq!(
        DraftGeneration::try_new((i64::MAX as u64) + 1)
            .err()
            .map(|error| error.field),
        Some("generation".to_owned())
    );
    Ok(())
}

type FieldChange = fn(&mut ResourceFields);

fn changed_resource(change: impl FnOnce(&mut ResourceFields)) -> Resource {
    let mut fields = (*resource()).clone();
    change(&mut fields);
    Resource::try_from_fields(fields).unwrap_or_else(|error| panic!("changed Resource: {error}"))
}

#[test]
fn preconditions_conflict_on_a_stale_head_or_changed_bundle()
-> Result<(), Box<dyn std::error::Error>> {
    let resource_id = ResourceId::try_new("resource-1")?;
    let head = RevisionId::try_new("head-1")?;
    let current = resource();
    let precondition = Precondition::HeadAndBundle {
        head: head.clone(),
        bundle_digest: current.bundle_digest.clone(),
    };
    assert!(
        precondition
            .check(&resource_id, Some(&head), &current)
            .is_ok()
    );
    let stale = RevisionId::try_new("head-2")?;
    let rebundled = changed_resource(|fields| fields.bundle_digest = BundleDigest::new("bundle-2"));
    let conflict_path = |result: Result<(), ConflictError>| result.err().map(|error| error.path);
    let conflict = Some("resource-1".to_owned());
    assert_eq!(
        conflict_path(precondition.check(&resource_id, Some(&stale), &current)),
        conflict
    );
    assert_eq!(
        conflict_path(precondition.check(&resource_id, None, &current)),
        conflict
    );
    assert_eq!(
        conflict_path(precondition.check(&resource_id, Some(&head), &rebundled)),
        conflict
    );
    assert!(
        Precondition::Head(head.clone())
            .check(&resource_id, Some(&head), &rebundled)
            .is_ok()
    );
    Ok(())
}

#[test]
fn authored_preconditions_ignore_metadata_but_not_authored_changes()
-> Result<(), Box<dyn std::error::Error>> {
    let resource_id = ResourceId::try_new("resource-1")?;
    let read_head = RevisionId::try_new("head-1")?;
    let moved_head = RevisionId::try_new("head-2")?;
    let read = resource();
    let precondition = Precondition::Authored(AuthoredDigest::of(&read));
    assert_eq!(precondition.head(), None);
    assert_eq!(precondition.bundle_digest(), None);

    let linked = changed_resource(|fields| {
        fields.sources = vec![NativeSourceRef {
            id: "claude-review".into(),
            harness: HarnessId::ClaudeCode,
            scope: Scope::User,
            project_id: None,
            logical_path: ".claude/skills/review".into(),
            real_path: "/native/claude/skills/review".into(),
            format: RepresentationFormat::AgentSkill,
            adopted_digest: "bundle".into(),
            delivered_bundle_digest: Some("bundle".into()),
            status: SourceStatus::InSync,
            ownership: crate::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        }];
        fields.origin = ResourceOrigin::Created;
        fields.updated_at = "2026-08-09T00:00:00.000Z".into();
        fields.created_at = "2026-08-09T00:00:00.000Z".into();
    });
    assert!(
        precondition
            .check(&resource_id, Some(&moved_head), &linked)
            .is_ok(),
        "a metadata-only revision keeps the authored state"
    );
    assert!(
        precondition
            .check(&resource_id, Some(&read_head), &read)
            .is_ok()
    );

    let conflict = Some("resource-1".to_owned());
    let authored_changes: [(&str, FieldChange); 6] = [
        ("description", |fields| {
            fields.description = "Review code".into();
        }),
        ("name", |fields| fields.name = "Review 2".into()),
        ("tags", |fields| fields.tags = vec!["style".into()]),
        ("version", |fields| fields.version = "1.0.1".into()),
        ("bundle", |fields| {
            fields.bundle_digest = BundleDigest::new("bundle-2");
        }),
        ("policy", |fields| {
            fields.invocation_policy.allow_model_invocation =
                !fields.invocation_policy.allow_model_invocation;
        }),
    ];
    for (field, change) in authored_changes {
        let edited = changed_resource(change);
        assert_eq!(
            precondition
                .check(&resource_id, Some(&read_head), &edited)
                .err()
                .map(|error| error.path),
            conflict,
            "{field} is authored"
        );
    }
    assert_eq!(
        precondition
            .check(&resource_id, None, &read)
            .err()
            .map(|error| error.path),
        conflict,
        "a Resource without a head never matches"
    );
    Ok(())
}

#[test]
fn authored_digests_accept_only_prefixed_sha256() {
    let digest = AuthoredDigest::of(&resource());
    assert_eq!(
        AuthoredDigest::try_new(digest.as_str()).ok(),
        Some(digest.clone())
    );
    for invalid in ["", "head-1", "sha256:ABC", &digest.as_str()[..20]] {
        assert!(
            matches!(
                AuthoredDigest::try_new(invalid),
                Err(ValidationError { .. })
            ),
            "{invalid:?}"
        );
    }
}

#[test]
fn resource_json_round_trip_preserves_wire_names_and_values() -> Result<(), serde_json::Error> {
    let resource = resource();
    let value = serde_json::to_value(&resource)?;
    assert_eq!(value["entrypointPath"], "SKILL.md");
    assert_eq!(value["kind"], "skill");
    assert_eq!(value["format"], "agent-skill");
    assert_eq!(serde_json::from_value::<Resource>(value)?, resource);
    Ok(())
}

#[test]
fn resource_deserialization_enforces_resource_invariants() -> Result<(), serde_json::Error> {
    let mut invalid_entrypoint = serde_json::to_value(resource())?;
    invalid_entrypoint["entrypointPath"] = json!("README.md");
    let refused = serde_json::from_value::<Resource>(invalid_entrypoint)
        .err()
        .map(|error| error.to_string());
    assert!(
        refused
            .as_deref()
            .is_some_and(|error| error.contains("entrypoint is absent")),
        "{refused:?}"
    );

    let mut invalid_kind = serde_json::to_value(resource())?;
    invalid_kind["kind"] = json!("prompt");
    let refused = serde_json::from_value::<Resource>(invalid_kind)
        .err()
        .map(|error| error.to_string());
    assert!(
        refused
            .as_deref()
            .is_some_and(|error| error.contains("unknown variant `prompt`")),
        "{refused:?}"
    );

    let mut duplicate_file = serde_json::to_value(resource())?;
    duplicate_file["files"] = json!([
        {
            "relativePath": "SKILL.md",
            "digest": "bundle",
            "size": 14,
            "mediaType": "text/markdown",
            "executable": false
        },
        {
            "relativePath": "SKILL.md",
            "digest": "bundle",
            "size": 14,
            "mediaType": "text/markdown",
            "executable": false
        }
    ]);
    let refused = serde_json::from_value::<Resource>(duplicate_file)
        .err()
        .map(|error| error.to_string());
    assert!(
        refused
            .as_deref()
            .is_some_and(|error| error.contains("duplicate paths")),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn missing_invocation_policy_uses_the_resource_default() -> Result<(), serde_json::Error> {
    let value = serde_json::to_value(resource())?;
    assert!(value.is_object());
    let mut object = value.as_object().cloned().unwrap_or_default();
    object.remove("invocationPolicy");
    let restored: Resource = serde_json::from_value(object.into())?;
    assert_eq!(restored.invocation_policy, InvocationPolicy::default());
    Ok(())
}

#[test]
fn policy_only_changes_invalidate_target_artifacts() {
    let current = resource();
    let mut next = current.clone();
    assert!(
        next.update_invocation_policy(InvocationPolicy {
            allow_model_invocation: true,
            user: InvocationSetting::Inherit,
        })
        .is_ok()
    );
    assert!(current.target_artifact_change(&next).is_some());
}

#[test]
fn resources_reject_misplaced_instruction_config_and_duplicate_source_ids() {
    let mut fields = resource().into_fields();
    fields.instruction = Some(InstructionConfig::default());
    assert_eq!(
        Resource::try_from_fields(fields)
            .err()
            .map(|error| error.field),
        Some("instruction".to_owned())
    );

    let source = NativeSourceRef {
        id: "source-1".into(),
        harness: HarnessId::Codex,
        scope: Scope::User,
        project_id: None,
        logical_path: ".agents/skills/review".into(),
        real_path: "/tmp/.agents/skills/review".into(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "digest".into(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: crate::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    let mut fields = resource().into_fields();
    fields.sources = vec![source.clone(), source];
    assert_eq!(
        Resource::try_from_fields(fields)
            .err()
            .map(|error| error.field),
        Some("sources".to_owned())
    );
}

#[test]
fn instruction_resources_reject_invocation_policy() {
    let mut fields = resource().into_fields();
    fields.kind = ResourceKind::Instruction;
    fields.instruction = Some(InstructionConfig::default());
    fields.invocation_policy = InvocationPolicy {
        allow_model_invocation: true,
        user: InvocationSetting::Inherit,
    };
    assert_eq!(
        Resource::try_from_fields(fields)
            .err()
            .map(|error| error.field),
        Some("invocationPolicy".to_owned())
    );
}

#[test]
fn resource_transition_tracks_target_artifact_inputs_and_ignores_bookkeeping() {
    let resource = resource();
    let Ok(unchanged) = resource.clone().replace_bundle(
        resource.format,
        resource.entrypoint_path.clone(),
        resource.entrypoint_content.clone(),
        resource.bundle_digest.clone(),
        resource.files.clone(),
        resource.updated_at.clone(),
    ) else {
        panic!("unchanged bundle should validate");
    };
    assert_eq!(
        unchanged.next_resource().bundle_digest,
        resource.bundle_digest
    );
    assert!(unchanged.effect().is_none());

    let Ok(changed) = resource.clone().replace_bundle(
        resource.format,
        resource.entrypoint_path.clone(),
        resource.entrypoint_content.clone(),
        BundleDigest::new("next-bundle"),
        resource.files.clone(),
        "2026-08-08T00:01:00.000Z".into(),
    ) else {
        panic!("changed bundle should validate");
    };
    let Some(effect) = changed.effect() else {
        panic!("digest change should have an effect");
    };
    assert_eq!(effect.resource_id(), &resource.id);
    assert!(matches!(
        effect,
        crate::resource::ResourceEffect::TargetArtifactChanged { previous_digest, next_digest, .. }
            if previous_digest == "bundle" && next_digest == "next-bundle"
    ));
    assert!(effect.invalidates_installations());

    let mut bookkeeping = resource.clone();
    if let Err(error) = bookkeeping.touch("2026-08-08T00:02:00.000Z".into()) {
        panic!("bookkeeping timestamp should validate: {error}");
    }
    let Ok(bookkeeping_transition) = resource.transition_to(bookkeeping) else {
        panic!("same-artifact bookkeeping transition should validate");
    };
    assert!(bookkeeping_transition.effect().is_none());

    let mut rendered_metadata = resource.clone().into_fields();
    rendered_metadata.name = "Renamed Review".into();
    rendered_metadata.slug = ResourceSlug::new("renamed-review");
    rendered_metadata.description = "Updated".into();
    let Ok(rendered_metadata) = Resource::try_from_fields(rendered_metadata) else {
        panic!("rendered metadata should validate");
    };
    let Ok(rendered_metadata_transition) = resource.transition_to(rendered_metadata) else {
        panic!("same-digest rendered metadata transition should validate");
    };
    assert!(rendered_metadata_transition.effect().is_some());

    let Ok(format_transition) = resource.replace_bundle(
        RepresentationFormat::PortableMarkdown,
        resource.entrypoint_path.clone(),
        resource.entrypoint_content.clone(),
        resource.bundle_digest.clone(),
        resource.files.clone(),
        resource.updated_at.clone(),
    ) else {
        panic!("same-digest representation change should validate");
    };
    assert!(format_transition.effect().is_some());

    let relocated_files = vec![ResourceFile {
        relative_path: "README.md".into(),
        digest: "bundle".into(),
        size: 14,
        media_type: "text/markdown".into(),
        executable: false,
    }];
    let Ok(entrypoint_transition) = resource.replace_bundle(
        resource.format,
        "README.md".into(),
        resource.entrypoint_content.clone(),
        resource.bundle_digest.clone(),
        relocated_files,
        resource.updated_at.clone(),
    ) else {
        panic!("same-digest entrypoint change should validate");
    };
    assert!(entrypoint_transition.effect().is_some());
}

#[test]
fn field_replacement_builds_one_validated_resource_transition() {
    let resource = resource();
    let mut fields = resource.clone().into_fields();
    fields.name = "Renamed review".into();
    fields.slug = ResourceSlug::new("renamed-review");
    fields.description = "Updated".into();

    let transition = resource
        .transition_fields(fields)
        .unwrap_or_else(|error| panic!("valid field transition: {error}"));
    assert_eq!(transition.next_resource().name, "Renamed review");
    assert!(transition.effect().is_some());

    let mut invalid = transition.next_resource().clone().into_fields();
    invalid.id = ResourceId::new("another-resource");
    assert_eq!(
        resource
            .transition_fields(invalid)
            .err()
            .map(|error| error.field),
        Some("id".to_owned())
    );
}

#[test]
fn source_statuses_and_timestamp_change_in_one_transition() {
    let mut fields = resource().into_fields();
    fields.sources = vec![
        NativeSourceRef {
            id: "source-1".into(),
            harness: HarnessId::Codex,
            scope: Scope::User,
            project_id: None,
            logical_path: ".agents/skills/review".into(),
            real_path: "/tmp/.agents/skills/review".into(),
            format: RepresentationFormat::AgentSkill,
            adopted_digest: "source-digest-1".into(),
            delivered_bundle_digest: None,
            status: SourceStatus::InSync,
            ownership: crate::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        },
        NativeSourceRef {
            id: "source-2".into(),
            harness: HarnessId::Cursor,
            scope: Scope::User,
            project_id: None,
            logical_path: ".cursor/skills/review".into(),
            real_path: "/tmp/.cursor/skills/review".into(),
            format: RepresentationFormat::AgentSkill,
            adopted_digest: "source-digest-2".into(),
            delivered_bundle_digest: None,
            status: SourceStatus::InSync,
            ownership: crate::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        },
    ];
    let resource = Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("resource with sources: {error}"));
    let transition = resource
        .transition_source_statuses(
            [
                ("source-1", SourceStatus::Missing),
                ("source-2", SourceStatus::Missing),
            ],
            Some("2026-08-08T00:03:00.000Z".into()),
        )
        .unwrap_or_else(|error| panic!("source status transition: {error}"));

    assert!(
        transition
            .next_resource()
            .sources
            .iter()
            .all(|source| source.status == SourceStatus::Missing)
    );
    assert_eq!(
        transition.next_resource().updated_at,
        "2026-08-08T00:03:00.000Z"
    );
    assert!(transition.effect().is_none());
    assert_eq!(resource.sources[0].status, SourceStatus::InSync);
    assert_eq!(
        resource
            .transition_source_statuses([("missing", SourceStatus::Missing)], None)
            .err()
            .map(|error| error.field),
        Some("sourceId".to_owned())
    );
}

#[test]
fn snapshot_uses_current_portable_package_version_and_omits_absent_optional_key()
-> Result<(), serde_json::Error> {
    let snapshot = LibrarySnapshot {
        schema_version: PortablePackageVersion,
        resources: vec![resource()],
        projects: vec![],
        targets: vec![],
        installation_receipts: vec![],
        history: vec![],
        harnesses: vec![],
        ignored_source_paths: None,
    };
    let value = serde_json::to_value(&snapshot)?;
    assert_eq!(value["schemaVersion"], CURRENT_PORTABLE_PACKAGE_VERSION);
    assert!(value.get("ignoredSourcePaths").is_none());
    assert_eq!(serde_json::from_value::<LibrarySnapshot>(value)?, snapshot);
    Ok(())
}

#[test]
fn slugify_falls_back_to_a_stable_slug_for_non_ascii_names() {
    let slug = slugify("你好");
    assert_eq!(slug.as_str(), "resource-670d9743");
    assert_eq!(slugify("  你好 "), slug);
    assert_ne!(slugify("再见"), slug);
    assert!(ResourceSlug::try_new(slug.as_str()).is_ok());
    assert_eq!(slugify("Café 你好").as_str(), "caf");
    let long = slugify(&"ab ".repeat(200));
    assert!(long.as_str().len() <= ResourceSlug::MAX_BYTES);
    assert!(!long.as_str().ends_with('-'));
    assert_eq!(slugify("  Review a PR!  ").as_str(), "review-a-pr");
}

#[test]
fn source_tracking_has_stable_wire_values() -> Result<(), serde_json::Error> {
    for (tracking, wire) in [
        (SourceTracking::Tracked, "managed"),
        (SourceTracking::Untracked, "external"),
    ] {
        assert_eq!(serde_json::to_value(tracking)?, json!(wire));
    }
    Ok(())
}

#[test]
fn discovery_source_tracking_distinguishes_managed_and_external_resources() {
    assert_eq!(DiscoveryStatus::Adopted.tracking(), SourceTracking::Tracked);
    assert_eq!(DiscoveryStatus::New.tracking(), SourceTracking::Untracked);
    assert_eq!(
        DiscoveryStatus::Conflict.tracking(),
        SourceTracking::Untracked
    );
}

#[test]
fn native_source_json_preserves_persisted_fields() -> Result<(), serde_json::Error> {
    let source = serde_json::from_value::<NativeSourceRef>(json!({
        "id": "source-1",
        "harness": "claude-code",
        "scope": "user",
        "projectId": null,
        "logicalPath": "/.claude/skills/review",
        "realPath": "/.claude/skills/review",
        "format": "agent-skill",
        "adoptedDigest": "baseline",
        "status": "missing"
    }))?;

    assert_eq!(source.status, SourceStatus::Missing);
    assert_eq!(source.adopted_digest, "baseline");
    let decoded = serde_json::from_value::<SourceStatus>(json!("modified"));
    assert!(
        matches!(&decoded, Err(error) if error.to_string().starts_with("unknown variant `modified`")),
        "{decoded:?}"
    );
    assert_eq!(SourceStatus::from_wire("modified"), None);
    Ok(())
}

#[test]
fn revision_parents_enforce_initial_merge_and_tombstone_shapes()
-> Result<(), Box<dyn std::error::Error>> {
    let left = RevisionId::try_new("left")?;
    let right = RevisionId::try_new("right")?;
    assert!(RevisionParents::initial().is_empty());
    assert_eq!(
        RevisionParents::ordinary(left.clone()).as_slice(),
        std::slice::from_ref(&left)
    );
    assert_eq!(
        RevisionParents::merge(left.clone(), right.clone())?.len(),
        2
    );
    assert_eq!(
        RevisionParents::try_new(vec![right.clone(), left.clone()])?.as_slice(),
        &[left.clone(), right]
    );
    assert_eq!(
        RevisionParents::merge(left.clone(), left.clone())
            .err()
            .map(|error| error.message),
        Some("A merge revision requires two distinct parents".to_owned())
    );
    assert_eq!(
        RevisionParents::initial()
            .validate_for_revision(true)
            .err()
            .map(|error| error.message),
        Some("A tombstone revision requires exactly one parent".to_owned())
    );
    assert!(
        RevisionParents::tombstone(left)
            .validate_for_revision(true)
            .is_ok()
    );
    assert_eq!(
        RevisionParents::try_new(vec![
            RevisionId::try_new("one")?,
            RevisionId::try_new("two")?,
            RevisionId::try_new("three")?,
        ])
        .err()
        .map(|error| error.message),
        Some("A Resource revision may have at most two parents".to_owned())
    );
    Ok(())
}

#[test]
fn nullable_and_optional_fields_match_effect_schema_strictness() {
    let target = json!({
        "id": "codex-user",
        "harness": "codex",
        "scope": "user",
        "label": "Codex user",
        "rootPath": "/tmp/codex",
        "projectId": null,
        "available": true
    });
    assert!(serde_json::from_value::<HarnessTarget>(target).is_ok());
    let without_project = serde_json::from_value::<HarnessTarget>(json!({
        "id": "codex-user",
        "harness": "codex",
        "scope": "user",
        "label": "Codex user",
        "rootPath": "/tmp/codex",
        "available": true
    }));
    assert!(
        matches!(&without_project, Err(error) if error.to_string() == "missing field `projectId`"),
        "{without_project:?}"
    );

    let null_paths = serde_json::from_value::<LibrarySnapshot>(json!({
        "schemaVersion": CURRENT_PORTABLE_PACKAGE_VERSION,
        "resources": [],
        "projects": [],
        "targets": [],
        "installations": [],
        "history": [],
        "harnesses": [],
        "ignoredSourcePaths": null
    }));
    assert!(
        matches!(&null_paths, Err(error) if error.to_string() == "invalid type: null, expected a sequence"),
        "{null_paths:?}"
    );
}
