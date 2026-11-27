//! Pure planning for canonical Resource authoring.
//!
//! The planner owns input validation, slug uniqueness, bundle construction, and domain
//! transitions. It deliberately returns data for the existing journaled publication path; it does
//! not acquire locks or write SQLite/filesystem state.

use super::BundleContent;
use domain::{
    identifiers::{BundleDigest, ResourceSlug, TagSet},
    inputs::{CreateResourceInput, UpdateResourceInput},
    library::LibrarySnapshot,
    resource::{Resource, ResourceFields, ResourceOrigin},
    revision::ResourceRevision,
};

pub(super) struct CanonicalCreatePlan {
    pub(super) resource: Resource,
    pub(super) bundle: Vec<BundleContent>,
}

pub(super) fn plan_create<I, C>(
    ids: &I,
    clock: &C,
    snapshot: &LibrarySnapshot,
    input: CreateResourceInput,
    origin: ResourceOrigin,
) -> Result<CanonicalCreatePlan, super::AuthoringError>
where
    I: super::IdGenerator,
    C: super::Clock,
{
    let CreateResourceInput {
        name: input_name,
        description: input_description,
        kind,
        content: input_content,
        tags: input_tags,
        invocation_policy,
    } = input;
    let name = super::validate_name(&input_name)?;
    let slug = super::free_invocation_slug(
        snapshot,
        ResourceSlug::for_invocation(&name, kind),
        &name,
        kind,
        &[None],
    )?;
    let description = super::validate_description(&description_or_declared(
        kind,
        input_description,
        &input_content,
    ))?;
    super::ensure_invocable_description(kind, invocation_policy, &description)?;
    let tags = TagSet::normalized(input_tags)?.into_inner();
    // Content is stored byte for byte, as an update stores it, apart from a Skill's frontmatter
    // `name` and `description`, which follow the fields. A blank body stays blank: delivery adds
    // the `# {name}` heading, and nothing instruction-like is written, since a Skill that loads
    // on its own would read it as its instructions.
    let content = with_identity(kind, &input_content, None, &slug, &description);
    super::validate_content(&content)?;
    let resource_id = super::validate_resource_id(&ids.next_id())?;
    if snapshot
        .resources
        .iter()
        .any(|resource| resource.id == resource_id)
    {
        return Err(
            super::ConflictError::new("Generated resource id already exists", resource_id).into(),
        );
    }
    let timestamp = super::validate_generated(&clock.now(), "clock")?;
    let entrypoint_path = super::entrypoint_for(kind).to_owned();
    let bundle = vec![BundleContent {
        relative_path: entrypoint_path.clone(),
        content: content.as_bytes().to_vec(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }];
    let manifest = super::manifest_for(&bundle)?;
    let resource = Resource::try_from_fields(ResourceFields {
        id: resource_id,
        name,
        slug,
        description,
        kind,
        invocation_policy,
        instruction: (kind == domain::resource::ResourceKind::Instruction)
            .then_some(domain::resource::InstructionConfig::default()),
        version: "1.0.0".to_owned(),
        author: "You".to_owned(),
        tags,
        created_at: timestamp.clone(),
        updated_at: timestamp,
        origin,
        format: domain::resource::RepresentationFormat::PortableMarkdown,
        entrypoint_path,
        entrypoint_content: content,
        bundle_digest: BundleDigest::of_manifest(&manifest),
        files: manifest,
        sources: Vec::new(),
    })?;
    Ok(CanonicalCreatePlan { resource, bundle })
}

/// The slug `current` keeps or takes when an edit names it `name`: its own while the name is
/// unchanged (a folder import's `review-2` keeps its suffix), else
/// [`ResourceSlug::after_rename`], which also keeps a slug the new name still makes and otherwise
/// derives the capped identifier.
fn renamed_slug(current: &Resource, name: &str) -> ResourceSlug {
    if current.name == name {
        return current.slug.clone();
    }
    current.slug.after_rename(name, current.kind)
}

pub(super) struct CanonicalUpdatePlan {
    pub(super) snapshot: LibrarySnapshot,
    pub(super) resource_id: String,
    pub(super) resource: Resource,
    pub(super) bundle: Vec<BundleContent>,
}

/// Plans an edit of `current`. `replacing` names a Resource the same operation deletes next,
/// whose name the edit may already take (Use theirs on a name clash).
pub(super) fn plan_update<C>(
    snapshot: &LibrarySnapshot,
    current_index: usize,
    current: &Resource,
    input: UpdateResourceInput,
    mut bundle: Vec<BundleContent>,
    clock: &C,
    replacing: Option<&domain::identifiers::ResourceId>,
) -> Result<CanonicalUpdatePlan, super::AuthoringError>
where
    C: super::Clock,
{
    let name = super::validate_name(&input.name)?;
    let slug = super::free_invocation_slug(
        snapshot,
        renamed_slug(current, &name),
        &name,
        current.kind,
        &[Some(&current.id), replacing],
    )?;
    let description = super::validate_description(&description_or_declared(
        current.kind,
        input.description,
        &input.content,
    ))?;
    let tags = TagSet::normalized(input.tags)?;
    super::validate_content(&input.content)?;
    let content = with_identity(
        current.kind,
        &input.content,
        Some(&current.entrypoint_content),
        &slug,
        &description,
    );

    let entrypoint = bundle
        .iter_mut()
        .find(|file| file.relative_path == current.entrypoint_path)
        .ok_or_else(|| {
            super::AuthoringError::RecoveryRequired(format!(
                "resource {} has no entrypoint in its verified bundle",
                current.id
            ))
        })?;
    entrypoint.content = content.as_bytes().to_vec();
    let manifest = super::manifest_for(&bundle)?;
    let mut fields = current.clone().into_fields();
    fields.name = name;
    fields.slug = slug;
    fields.description = description;
    fields.tags = tags.into_inner();
    fields.invocation_policy = input.invocation_policy;
    fields.entrypoint_content = content;
    fields.bundle_digest = BundleDigest::of_manifest(&manifest);
    fields.files = manifest;
    fields.updated_at = super::validate_generated(&clock.now(), "clock")?;
    let transition = current.transition_fields(fields)?;

    let mut next = snapshot.clone();
    let resource_id = super::apply_resource_transition(&mut next, current_index, transition)?;
    let resource = next.resources[current_index].clone();
    Ok(CanonicalUpdatePlan {
        snapshot: next,
        resource_id,
        resource,
        bundle,
    })
}

/// A Skill's entrypoint with its frontmatter `name` and `description` taken from the fields
/// ([`domain::skill_frontmatter::with_skill_identity`]); other kinds' content as written.
fn with_identity(
    kind: domain::resource::ResourceKind,
    content: &str,
    previous: Option<&str>,
    slug: &ResourceSlug,
    description: &str,
) -> String {
    if kind == domain::resource::ResourceKind::Skill {
        domain::skill_frontmatter::with_skill_identity(
            content,
            previous,
            slug.as_str(),
            description,
        )
    } else {
        content.to_owned()
    }
}

/// The Description field, or for a Skill whose field is empty, the description its content's
/// own frontmatter declares (a Skill created or imported whole), so rebuilding the frontmatter
/// from the fields never blanks it. A body alone declares none, so clearing the field clears it.
fn description_or_declared(
    kind: domain::resource::ResourceKind,
    description: String,
    content: &str,
) -> String {
    if kind == domain::resource::ResourceKind::Skill && description.trim().is_empty() {
        domain::skill_frontmatter::frontmatter_description(content).unwrap_or(description)
    } else {
        description
    }
}

/// Plans a Resource whose content, metadata, and bundle equal an earlier revision.
///
/// Machine-local state (native sources, origin, format) is kept from the current Resource, so the
/// restore behaves like any other canonical edit for installs. An unchanged
/// manifest keeps the revision's (possibly legacy) bundle digest.
pub(super) fn plan_restore<C>(
    snapshot: &LibrarySnapshot,
    current_index: usize,
    current: &Resource,
    revision: &ResourceRevision,
    bundle: Vec<BundleContent>,
    clock: &C,
) -> Result<CanonicalUpdatePlan, super::AuthoringError>
where
    C: super::Clock,
{
    let slug = super::free_invocation_slug(
        snapshot,
        renamed_slug(current, &revision.name),
        &revision.name,
        current.kind,
        &[Some(&current.id)],
    )?;
    let manifest = super::manifest_for(&bundle)?;
    let entrypoint = bundle
        .iter()
        .find(|file| file.relative_path == revision.entrypoint_path)
        .ok_or_else(|| {
            super::AuthoringError::RecoveryRequired(format!(
                "revision {} has no entrypoint in its pinned bundle",
                revision.revision_id()
            ))
        })?;
    let entrypoint_content = String::from_utf8(entrypoint.content.clone()).map_err(|_| {
        super::ValidationError::new("Restored entrypoint must be UTF-8 text", "entrypointPath")
    })?;
    let mut fields = current.clone().into_fields();
    fields.name.clone_from(&revision.name);
    fields.slug = slug;
    fields.description.clone_from(&revision.description);
    fields.invocation_policy = revision.invocation_policy;
    fields.instruction.clone_from(&revision.instruction);
    fields.version.clone_from(&revision.version);
    fields.author.clone_from(&revision.author);
    fields.tags.clone_from(&revision.tags);
    fields.entrypoint_path.clone_from(&revision.entrypoint_path);
    fields.entrypoint_content = entrypoint_content;
    fields.bundle_digest = BundleDigest::of_manifest(&manifest);
    fields.files = manifest;
    fields.updated_at = super::validate_generated(&clock.now(), "clock")?;
    let transition = current.transition_fields(fields)?;

    let mut next = snapshot.clone();
    let resource_id = super::apply_resource_transition(&mut next, current_index, transition)?;
    let resource = next.resources[current_index].clone();
    Ok(CanonicalUpdatePlan {
        snapshot: next,
        resource_id,
        resource,
        bundle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{
        installation::{HarnessTarget, InstallationReceipt},
        library::{HistoryEntry, PortablePackageVersion, Project},
    };

    #[derive(Clone, Copy)]
    struct FixedIds;

    impl super::super::IdGenerator for FixedIds {
        fn next_id(&self) -> String {
            "resource-fixed".to_owned()
        }
    }

    #[derive(Clone, Copy)]
    struct FixedClock;

    impl super::super::Clock for FixedClock {
        fn now(&self) -> String {
            "2026-01-01T00:00:00.000Z".to_owned()
        }
    }

    fn empty_snapshot() -> LibrarySnapshot {
        LibrarySnapshot {
            schema_version: PortablePackageVersion,
            resources: Vec::new(),
            projects: Vec::<Project>::new(),
            targets: Vec::<HarnessTarget>::new(),
            installation_receipts: Vec::<InstallationReceipt>::new(),
            history: Vec::<HistoryEntry>::new(),
            harnesses: Vec::new(),
            ignored_source_paths: Some(Vec::new()),
        }
    }

    #[test]
    fn canonical_create_plan_applies_safe_defaults_without_publishing() {
        let plan = plan_create(
            &FixedIds,
            &FixedClock,
            &empty_snapshot(),
            crate::test_support::skill_input("A skill", ""),
            ResourceOrigin::Created,
        )
        .unwrap_or_else(|error| panic!("valid plan: {error}"));

        assert_eq!(plan.resource.id, "resource-fixed");
        assert_eq!(plan.bundle.len(), 1);
        // A blank body stays blank; delivery adds the name's heading.
        assert_eq!(plan.resource.entrypoint_content, "");
        assert!(plan.bundle[0].content.is_empty());
        // No description is made up from the name.
        assert_eq!(plan.resource.description, "");
        assert_eq!(plan.resource.slug.as_str(), "a-skill");
        assert!(plan.resource.sources.is_empty());
    }

    fn invocable_skill(name: &str, description: &str) -> CreateResourceInput {
        CreateResourceInput {
            description: description.to_owned(),
            invocation_policy: domain::resource::InvocationPolicy {
                allow_model_invocation: true,
                ..domain::resource::InvocationPolicy::default()
            },
            ..crate::test_support::skill_input(name, "")
        }
    }

    /// A Skill that loads on its own is refused without a description, and kept as written with
    /// one; a Skill invoked only by hand may leave it empty.
    #[test]
    fn an_automatically_invoked_skill_needs_a_description() {
        let refused = plan_create(
            &FixedIds,
            &FixedClock,
            &empty_snapshot(),
            invocable_skill("Review", "  "),
            ResourceOrigin::Created,
        );
        let Err(super::super::AuthoringError::Validation(error)) = refused else {
            panic!("an empty description must be refused");
        };
        assert_eq!(
            (error.field.as_str(), error.message.as_str()),
            (
                "description",
                super::super::validation::INVOCABLE_DESCRIPTION_REQUIRED
            )
        );

        let plan = plan_create(
            &FixedIds,
            &FixedClock,
            &empty_snapshot(),
            invocable_skill("Review", "Reviews a pull request."),
            ResourceOrigin::Created,
        )
        .unwrap_or_else(|error| panic!("valid plan: {error}"));
        assert_eq!(plan.resource.description, "Reviews a pull request.");
    }

    /// A Skill created whole without a Description keeps the description its frontmatter
    /// declares, and its bytes, rather than having the rebuild blank it.
    #[test]
    fn a_skill_without_a_description_takes_its_frontmatters() {
        let content = "---\nname: review\ndescription: Reviews a screen.\n---\n# Review\n";
        let plan = plan_create(
            &FixedIds,
            &FixedClock,
            &empty_snapshot(),
            CreateResourceInput {
                invocation_policy: invocable_skill("Review", "").invocation_policy,
                ..crate::test_support::skill_input("Review", content)
            },
            ResourceOrigin::Created,
        )
        .unwrap_or_else(|error| panic!("valid plan: {error}"));
        assert_eq!(plan.resource.description, "Reviews a screen.");
        assert_eq!(plan.resource.entrypoint_content, content);
        assert_eq!(plan.bundle[0].content, content.as_bytes());
    }

    /// An 88-character name keeps every character as its name and is delivered under a slug of
    /// at most 64 bytes, cut where a word ends.
    #[test]
    fn a_long_name_is_delivered_under_a_capped_slug() {
        let name = "Review pull requests for security regressions and summarize the risky changes, thank you";
        let plan = plan_create(
            &FixedIds,
            &FixedClock,
            &empty_snapshot(),
            crate::test_support::skill_input(name, ""),
            ResourceOrigin::Created,
        )
        .unwrap_or_else(|error| panic!("valid plan: {error}"));
        assert_eq!(plan.resource.name, name);
        assert_eq!(
            plan.resource.slug.as_str(),
            "review-pull-requests-for-security-regressions-and-summarize-the"
        );

        // Uniqueness is checked after the cut: a name differing only past it takes a suffix,
        // cut further so the identifier stays within 64 bytes.
        let mut snapshot = empty_snapshot();
        snapshot
            .resources
            .push(renumbered(plan.resource, "resource-1"));
        let second = plan_create(
            &FixedIds,
            &FixedClock,
            &snapshot,
            crate::test_support::skill_input(
                "Review pull requests for security regressions and summarize the risky commits",
                "",
            ),
            ResourceOrigin::Created,
        )
        .unwrap_or_else(|error| panic!("a cut name takes a suffix: {error}"));
        assert_eq!(
            second.resource.slug.as_str(),
            "review-pull-requests-for-security-regressions-and-summarize-th-2"
        );
        assert!(
            second.resource.slug.as_str().len()
                <= domain::identifiers::ResourceSlug::MAX_INVOCATION_BYTES
        );

        // A name that fits is its own identifier: the same name again is taken.
        let review = plan_create(
            &FixedIds,
            &FixedClock,
            &snapshot,
            crate::test_support::skill_input("Review", ""),
            ResourceOrigin::Created,
        )
        .unwrap_or_else(|error| panic!("valid plan: {error}"));
        snapshot
            .resources
            .push(renumbered(review.resource, "resource-2"));
        let clash = plan_create(
            &FixedIds,
            &FixedClock,
            &snapshot,
            crate::test_support::skill_input("Review", ""),
            ResourceOrigin::Created,
        );
        assert!(
            matches!(clash, Err(super::super::AuthoringError::NameTaken(_))),
            "an uncut name that is taken must be refused"
        );
    }

    /// `resource` under `id`, so a plan from [`FixedIds`] can follow it into the same snapshot.
    fn renumbered(resource: Resource, id: &str) -> Resource {
        let mut fields = resource.into_fields();
        fields.id = domain::identifiers::ResourceId::try_new(id)
            .unwrap_or_else(|error| panic!("valid id: {error}"));
        Resource::try_from_fields(fields).unwrap_or_else(|error| panic!("valid resource: {error}"))
    }
}
