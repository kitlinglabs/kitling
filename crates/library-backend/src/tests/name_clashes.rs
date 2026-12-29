//! One-click installs and taken names.

use super::upstream::{
    Fixture, committed, fixture, install_plugin, latest_origin, own_skill_id, plugin_kind,
    plugin_preview, resource, snapshot,
};
use super::*;
use domain::revision::RevisionOrigin;
use domain::trust::ApprovalKind;
use domain::upstream::{UpstreamSnapshot, UpstreamSourceKind};
use engine::install_preview::{InstallPreview, ReviewedInstall, WaitingApprovals};
use engine::one_click::{
    InstallChoices, NameAnswer, OneClickRefusal, install_questions, one_click_members,
};
use engine::upstream::{MemberChoice, ReviewedUpstream};

const THEIR_OWN: &str = "---\nname: Own skill\ndescription: Theirs.\n---\n# Theirs\n";

fn one_click_with(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    choices: &InstallChoices,
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    let preview = plugin_preview(fixture, kind, snapshot)?;
    Ok(ReviewedUpstream {
        kind: kind.clone(),
        base_pin: None,
        commit: snapshot.commit.clone(),
        upstream_digest: snapshot.upstream_digest.clone(),
        members: one_click_members(&preview, choices)?,
        request_id: None,
        project_id: None,
        origin: engine::upstream::InstallOrigin::Reviewed,
    })
}

fn one_click(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    one_click_with(fixture, kind, snapshot, &InstallChoices::default())
}

fn install_one_click_with(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    choices: &InstallChoices,
) -> Result<Vec<ResourceId>, Box<dyn Error>> {
    let reviewed = one_click_with(fixture, kind, snapshot, choices)?;
    Ok(committed(install_plugin(fixture, kind, snapshot, reviewed)?)?.1)
}

fn install_one_click(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Result<Vec<ResourceId>, Box<dyn Error>> {
    install_one_click_with(fixture, kind, snapshot, &InstallChoices::default())
}

fn waiting(fixture: &Fixture) -> Result<WaitingApprovals, Box<dyn Error>> {
    let CommandResult::WaitingApprovals { approvals } =
        fixture
            .coordinator
            .execute(LibraryCommand::ReadWaitingApprovals {
                generation: fixture.coordinator.current_generation()?,
            })?
    else {
        return Err("the approvals query did not complete".into());
    };
    Ok(*approvals)
}

fn names(fixture: &Fixture) -> Result<Vec<String>, Box<dyn Error>> {
    let mut names = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .map(|resource| resource.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    Ok(names)
}

fn plugin_with_permission() -> Result<UpstreamSnapshot, Box<dyn Error>> {
    let notes =
        super::upstream::NOTES.replace("---\n# Notes", "allowed-tools: Bash(*)\n---\n# Notes");
    snapshot(
        'a',
        &[
            ("skills/notes/SKILL.md", &notes, false),
            (
                "skills/notes/scripts/run.sh",
                "#!/bin/sh\necho notes\n",
                true,
            ),
        ],
    )
}

#[test]
fn a_one_click_install_declines_every_permission_and_leaves_nothing_waiting()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let installed = install_one_click(&fixture, &kind, &plugin_with_permission()?)?;
    let waiting = waiting(&fixture)?;
    assert_eq!(waiting.count(), 0, "nothing waits: {waiting:?}");
    let store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(
        store
            .file_declines(installed[0].as_str())?
            .iter()
            .map(|decline| (decline.path.as_str(), decline.kind))
            .collect::<Vec<_>>(),
        [("SKILL.md", ApprovalKind::Permissions)]
    );
    assert!(store.file_approvals(installed[0].as_str())?.is_empty());
    let delivered = store
        .delivery_resource_with_files(&crate::RULES, installed[0].as_str())?
        .ok_or("delivered")?;
    assert!(delivered.without_permissions);
    assert!(
        !delivered
            .resource
            .entrypoint_content
            .contains("allowed-tools"),
        "the declined field is left out"
    );
    Ok(())
}

#[test]
fn a_one_click_install_allowing_permissions_delivers_them() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let choices = InstallChoices {
        allow_permissions: true,
        ..InstallChoices::default()
    };
    let installed = install_one_click_with(&fixture, &kind, &plugin_with_permission()?, &choices)?;
    assert_eq!(waiting(&fixture)?.count(), 0);
    let store = LibraryStore::open(fixture.library.path())?;
    assert_eq!(
        store.file_declines(installed[0].as_str())?,
        [] as [domain::trust::FileApproval; 0]
    );
    assert_eq!(
        store
            .file_approvals(installed[0].as_str())?
            .iter()
            .map(|approval| (approval.path.as_str(), approval.kind))
            .collect::<Vec<_>>(),
        [("SKILL.md", ApprovalKind::Permissions)]
    );
    let delivered = store
        .delivery_resource_with_files(&crate::RULES, installed[0].as_str())?
        .ok_or("delivered")?;
    assert!(!delivered.without_permissions);
    assert!(
        delivered
            .resource
            .entrypoint_content
            .contains("allowed-tools"),
        "the allowed field is delivered"
    );
    Ok(())
}

#[test]
fn keep_yours_skips_the_clashing_member() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let existing = own_skill_id(&fixture)?;
    let before = resource(&fixture, &existing)?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot(
        'a',
        &[
            ("skills/own/SKILL.md", THEIR_OWN, false),
            ("skills/notes/SKILL.md", super::upstream::NOTES, false),
        ],
    )?;
    let questions = install_questions(&plugin_preview(&fixture, &kind, &snapshot)?);
    let asked = questions.name_questions().collect::<Vec<_>>();
    let [own] = asked.as_slice() else {
        return Err(format!("one name question: {asked:?}").into());
    };
    assert_eq!(own.name, "Own skill");
    let choices = InstallChoices {
        names: std::collections::BTreeMap::from([(
            own.upstream_path.clone(),
            NameAnswer::KeepYours,
        )]),
        ..InstallChoices::default()
    };
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;
    assert!(
        reviewed
            .members
            .iter()
            .any(|member| member.choice == MemberChoice::Skip)
    );
    let (source_id, installed) = committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    assert_eq!(installed.len(), 1, "only the free member installs");
    assert_eq!(names(&fixture)?, ["Own skill", "release-notes"]);
    let after = resource(&fixture, &existing)?;
    assert_eq!(
        after.bundle_digest, before.bundle_digest,
        "yours is untouched"
    );
    let stored = LibraryStore::open(fixture.library.path())?
        .upstream_source(source_id.as_str())?
        .ok_or("stored")?;
    assert_eq!(
        stored.members.len(),
        1,
        "the skipped member does not follow"
    );
    assert!(stored.member(existing.as_str()).is_none());
    Ok(())
}

#[test]
fn keeping_yours_of_every_member_is_nothing_to_add() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", THEIR_OWN, false)])?;
    let preview = plugin_preview(&fixture, &kind, &snapshot)?;
    let choices = InstallChoices {
        names: install_questions(&preview)
            .name_questions()
            .map(|clash| (clash.upstream_path.clone(), NameAnswer::KeepYours))
            .collect(),
        ..InstallChoices::default()
    };
    assert_eq!(choices.names.len(), 1);
    assert_eq!(
        one_click_members(&preview, &choices),
        Err(OneClickRefusal::NothingToAdd)
    );
    Ok(())
}

fn replace_every_name(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Result<InstallChoices, Box<dyn Error>> {
    let choices = InstallChoices {
        names: install_questions(&plugin_preview(fixture, kind, snapshot)?)
            .name_questions()
            .map(|clash| (clash.upstream_path.clone(), NameAnswer::Replace))
            .collect(),
        ..InstallChoices::default()
    };
    assert!(!choices.names.is_empty(), "a name is asked");
    Ok(choices)
}

fn entrypoint_text(fixture: &Fixture, resource_id: &ResourceId) -> Result<String, Box<dyn Error>> {
    let current = resource(fixture, resource_id)?;
    Ok(fs::read_to_string(
        storage::canonical_resource_root(fixture.library.path(), current.id.as_str())?
            .join(&current.entrypoint_path),
    )?)
}

fn revision_digests(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<Vec<String>, Box<dyn Error>> {
    Ok(LibraryStore::open(fixture.library.path())?.recoverable_bundle_digests(resource_id)?)
}

#[test]
fn replace_makes_the_existing_skill_follow_the_source_with_the_incoming_files()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let existing = own_skill_id(&fixture)?;
    let before = resource(&fixture, &existing)?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", THEIR_OWN, false)])?;
    let choices = replace_every_name(&fixture, &kind, &snapshot)?;
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;
    assert_eq!(
        reviewed.members[0].choice,
        MemberChoice::Replace(existing.clone())
    );
    let (source_id, changed) = committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    assert_eq!(
        changed,
        std::slice::from_ref(&existing),
        "the replaced skill is delivered again"
    );
    assert_eq!(names(&fixture)?, ["Own skill"], "one Resource has the name");
    let after = resource(&fixture, &existing)?;
    assert_ne!(after.bundle_digest, before.bundle_digest);
    assert!(entrypoint_text(&fixture, &existing)?.contains("# Theirs"));
    assert!(matches!(
        latest_origin(&fixture, &existing)?,
        Some(RevisionOrigin::ReceivedFromUpstream { .. })
    ));
    assert!(
        revision_digests(&fixture, &existing)?.contains(&before.bundle_digest.to_string()),
        "the earlier version stays in its history"
    );
    assert_eq!(waiting(&fixture)?.count(), 0, "nothing waits");
    let stored = LibraryStore::open(fixture.library.path())?
        .upstream_source(source_id.as_str())?
        .ok_or("stored")?;
    assert!(
        stored.member(existing.as_str()).is_some(),
        "it follows the source"
    );
    Ok(())
}

#[test]
fn replace_switches_a_skill_that_follows_another_source() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first_kind = UpstreamSourceKind::Git {
        url: domain::upstream::SourceUrl::parse("https://github.com/other/notes")?,
        path: None,
        reference: None,
    };
    let first = snapshot('a', &[("notes/SKILL.md", super::upstream::NOTES, false)])?;
    let reviewed = one_click(&fixture, &first_kind, &first)?;
    let (first_id, installed) =
        committed(install_plugin(&fixture, &first_kind, &first, reviewed)?)?;
    let [notes] = installed.as_slice() else {
        return Err(format!("one member: {installed:?}").into());
    };
    let kind = plugin_kind("plugins/release-tools", None)?;
    let newer = super::upstream::NOTES.replace("# Notes", "# Newer notes");
    let second = snapshot('b', &[("skills/notes/SKILL.md", &newer, false)])?;
    let preview = plugin_preview(&fixture, &kind, &second)?;
    let incoming = preview.members[0]
        .preview
        .as_ref()
        .map_err(ToString::to_string)?;
    assert_eq!(
        incoming.linkable, None,
        "it follows a source, so it cannot link"
    );
    assert_eq!(incoming.replaceable_id(), Some(notes));
    let choices = replace_every_name(&fixture, &kind, &second)?;
    let reviewed = one_click_with(&fixture, &kind, &second, &choices)?;
    let (source_id, changed) = committed(install_plugin(&fixture, &kind, &second, reviewed)?)?;
    assert_eq!(changed, std::slice::from_ref(notes));
    assert!(entrypoint_text(&fixture, notes)?.contains("# Newer notes"));
    let store = LibraryStore::open(fixture.library.path())?;
    assert!(
        store.upstream_source(first_id.as_str())?.is_none(),
        "the source it left has no member and goes"
    );
    assert!(
        store
            .upstream_source(source_id.as_str())?
            .ok_or("stored")?
            .member(notes.as_str())
            .is_some()
    );
    assert_eq!(names(&fixture)?, ["Own skill", "release-notes"]);
    Ok(())
}

#[test]
fn replace_keeps_an_edited_harness_copy_as_a_version() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let existing = own_skill_id(&fixture)?;
    let before = resource(&fixture, &existing)?;
    let copy = fixture.home.path().join(".claude/skills/own-skill");
    fs::create_dir_all(&copy)?;
    fs::write(
        copy.join("SKILL.md"),
        "---\nname: Own skill\ndescription: Mine.\n---\n# Edited in my harness\n",
    )?;
    let (_, result) = fixture.coordinator.observe_sources()?;
    fixture
        .coordinator
        .mutate(LibraryMutation::AdoptNativeResources {
            candidates: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        })?;
    let joined = resource(&fixture, &existing)?;
    assert!(
        !joined.sources.is_empty(),
        "the copy joined the skill by name"
    );
    assert_eq!(
        joined.bundle_digest, before.bundle_digest,
        "the Library is kept"
    );
    let copy_digest = harnesses::folder_import::read_folder(&copy)?
        .digest
        .to_string();
    assert!(
        !revision_digests(&fixture, &existing)?.contains(&copy_digest),
        "the Library has no version of the copy yet"
    );

    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", THEIR_OWN, false)])?;
    let choices = replace_every_name(&fixture, &kind, &snapshot)?;
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;
    let (source_id, changed) = committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    assert_eq!(changed, std::slice::from_ref(&existing));
    assert_eq!(names(&fixture)?, ["Own skill"]);
    assert!(entrypoint_text(&fixture, &existing)?.contains("# Theirs"));
    assert!(matches!(
        latest_origin(&fixture, &existing)?,
        Some(RevisionOrigin::ReceivedFromUpstream { .. })
    ));
    let kept = revision_digests(&fixture, &existing)?;
    assert!(kept.contains(&copy_digest), "the edited copy is a version");
    assert!(kept.contains(&before.bundle_digest.to_string()));
    let after = resource(&fixture, &existing)?;
    assert!(
        after.sources.is_empty(),
        "one baseline is in charge: the source's"
    );
    assert!(!copy.exists(), "the copy left the harness folder");
    assert!(
        LibraryStore::open(fixture.library.path())?
            .upstream_source(source_id.as_str())?
            .ok_or("stored")?
            .member(existing.as_str())
            .is_some()
    );
    Ok(())
}

fn import_skill(fixture: &Fixture, skill: &str) -> Result<ResourceId, Box<dyn Error>> {
    let folder = fixture.home.path().join("folders/review");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("SKILL.md"), skill)?;
    let path = folder.display().to_string();
    let CommandResult::InstallPreview { preview } =
        fixture
            .coordinator
            .execute(LibraryCommand::PreviewInstall {
                generation: fixture.coordinator.current_generation()?,
                source: engine::install_preview::InstallSource::Folder { path: path.clone() },
                project_id: None,
            })?
    else {
        return Err("the folder was not previewed".into());
    };
    let preview: InstallPreview = preview.map_err(|refusal| refusal.to_string())?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = fixture.coordinator.mutate(LibraryMutation::ImportFolder {
        path,
        project_id: None,
        reviewed: Box::new(ReviewedInstall {
            bundle_digest: Some(preview.bundle_digest),
            ..ReviewedInstall::default()
        }),
    })?
    else {
        return Err("the folder was not imported".into());
    };
    Ok(resource_id)
}

#[test]
fn an_identical_clashing_member_links() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let review = "---\nname: review\ndescription: Reviews code.\n---\n# Review\n";
    let existing = import_skill(&fixture, review)?;
    let before = names(&fixture)?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/review/SKILL.md", review, false)])?;
    let reviewed = one_click(&fixture, &kind, &snapshot)?;
    assert_eq!(
        reviewed.members[0].choice,
        MemberChoice::Link(existing),
        "the same files link"
    );
    let (_, installed) = committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    assert!(installed.is_empty(), "no new Resource: {installed:?}");
    assert_eq!(names(&fixture)?, before, "no new Resource");
    Ok(())
}

fn slugs(fixture: &Fixture) -> Result<Vec<String>, Box<dyn Error>> {
    let mut slugs = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .map(|resource| resource.slug.to_string())
        .collect::<Vec<_>>();
    slugs.sort();
    Ok(slugs)
}

fn git_kind(url: &str) -> Result<UpstreamSourceKind, Box<dyn Error>> {
    Ok(UpstreamSourceKind::Git {
        url: domain::upstream::SourceUrl::parse(url)?,
        path: None,
        reference: None,
    })
}

const REVIEW: &str = "---\nname: review\ndescription: Reviews.\n---\n\n# Review\n";

fn with_own_review(fixture: &Fixture) -> Result<ResourceId, Box<dyn Error>> {
    let own = ResourceAuthoring::default().create_resource(
        fixture.library.path(),
        skill_input("review", "# My review\n"),
    )?;
    Ok(ResourceId::try_new(own.id.to_string())?)
}

/// `acme/review` brings a `review` beside the person's: theirs keeps the name, and the newcomer
/// takes its source's too.
#[test]
fn a_repositorys_skill_of_a_taken_name_takes_a_longer_one() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let own = with_own_review(&fixture)?;
    let kind = git_kind("https://github.com/acme/review")?;
    let snapshot = snapshot('a', &[("SKILL.md", REVIEW, false)])?;
    let questions = install_questions(&plugin_preview(&fixture, &kind, &snapshot)?);
    assert_eq!(
        questions.clashes[0]
            .both_as
            .as_ref()
            .map(domain::identifiers::ResourceSlug::as_str),
        Some("acme-review"),
        "what Keep both says it is added as"
    );

    install_one_click(&fixture, &kind, &snapshot)?;

    assert_eq!(slugs(&fixture)?, ["acme-review", "own-skill", "review"]);
    assert_eq!(resource(&fixture, &own)?.slug, "review");
    Ok(())
}

/// With the longer name taken too, there is no number to fall back on: only the person can name
/// it, and until they do nothing of it is installed.
/// A Kitling pick says only which pick it is: its files' repository names the newcomer.
#[test]
fn a_kitling_picks_skill_of_a_taken_name_is_named_for_its_repository() -> Result<(), Box<dyn Error>>
{
    let fixture = fixture()?;
    with_own_review(&fixture)?;
    let kind = UpstreamSourceKind::KitlingCatalog {
        entry: domain::upstream::UpstreamName::parse("review")?,
    };
    let snapshot = snapshot('a', &[("SKILL.md", REVIEW, false)])?.from_repository(
        domain::upstream::SourceUrl::parse("https://github.com/acme/skills")?,
    );
    install_one_click_with(&fixture, &kind, &snapshot, &InstallChoices::default())?;
    assert_eq!(
        slugs(&fixture)?
            .into_iter()
            .filter(|slug| slug.ends_with("review"))
            .collect::<Vec<_>>(),
        ["review", "skills-review"]
    );
    Ok(())
}

#[test]
fn a_skill_whose_longer_name_is_taken_too_is_asked_about() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    with_own_review(&fixture)?;
    ResourceAuthoring::default().create_resource(
        fixture.library.path(),
        skill_input("acme-review", "# Another\n"),
    )?;
    let before = slugs(&fixture)?;
    let kind = git_kind("https://github.com/acme/review")?;
    let snapshot = snapshot('a', &[("SKILL.md", REVIEW, false)])?;
    let preview = plugin_preview(&fixture, &kind, &snapshot)?;
    assert_eq!(install_questions(&preview).clashes[0].both_as, None);
    assert_eq!(
        one_click_members(&preview, &InstallChoices::default()),
        Err(OneClickRefusal::NothingToAdd)
    );
    let named = |slug: &str| -> Result<InstallChoices, Box<dyn Error>> {
        Ok(InstallChoices {
            names: std::collections::BTreeMap::from([(
                None,
                NameAnswer::KeepBoth(domain::identifiers::ResourceSlug::try_new(slug)?),
            )]),
            ..InstallChoices::default()
        })
    };
    let Err(refused) = install_one_click_with(&fixture, &kind, &snapshot, &named("review")?) else {
        return Err("a name still taken is refused".into());
    };
    let refused = format!("{refused:?}");
    assert!(
        refused.contains("NameTaken(ResourceNameTaken") && refused.contains("slug: \"review\""),
        "{refused}"
    );
    assert_eq!(slugs(&fixture)?, before);

    install_one_click_with(&fixture, &kind, &snapshot, &named("team-review")?)?;
    assert!(slugs(&fixture)?.contains(&"team-review".to_owned()));
    Ok(())
}

/// The person's `review` and plugin release-tools' `review`, in every harness that takes skills:
/// each by its own name, in its folder and in what it says it is called.
#[test]
fn an_own_skill_and_a_plugins_of_one_name_are_both_delivered_everywhere()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let own = with_own_review(&fixture)?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/review/SKILL.md", REVIEW, false)])?;
    let theirs = install_one_click(&fixture, &kind, &snapshot)?;
    let [theirs] = theirs.as_slice() else {
        return Err(format!("one member expected: {theirs:?}").into());
    };
    let store = LibraryStore::open(fixture.library.path())?;
    let environment = installed_home_environment(fixture.home.path());
    let mut library = load_test_snapshot(fixture.library.path())?;
    apply_harness_inventory(&mut library, &environment);
    let mut harnesses = std::collections::BTreeSet::new();
    for target in library
        .targets
        .iter()
        .filter(|target| target.scope == Scope::User && target.supports_kind(ResourceKind::Skill))
    {
        for (id, name) in [(&own, "review"), (theirs, "release-tools-review")] {
            let delivered = store
                .delivery_resource_with_files(&crate::RULES, id.as_str())?
                .ok_or("delivered")?;
            let rendered =
                harnesses::catalog::render(&delivered.resource, &delivered.bundle, target)?;
            assert!(
                rendered
                    .artifact_relative_path
                    .ends_with(&format!("/{name}")),
                "{:?}: {}",
                target.harness,
                rendered.artifact_relative_path
            );
            let text = String::from_utf8_lossy(&rendered.files[0].content).into_owned();
            assert!(text.contains(&format!("name: {name}\n")), "{text}");
        }
        harnesses.insert(target.harness);
    }
    assert!(harnesses.len() >= 5, "{harnesses:?}");
    Ok(())
}

/// Two skills of one name in one source: a repository's second takes the longer name, and a
/// plugin's is asked about, since both would be delivered as `release-tools-review`.
#[test]
fn a_second_skill_of_one_name_in_one_source_never_takes_the_firsts() -> Result<(), Box<dyn Error>> {
    const ANOTHER: &str = "---\nname: review\ndescription: Another.\n---\n\n# Another\n";
    let second = |kind: &UpstreamSourceKind| -> Result<Option<String>, Box<dyn Error>> {
        let fixture = fixture()?;
        let snapshot = snapshot(
            'a',
            &[
                ("skills/first/SKILL.md", REVIEW, false),
                ("skills/second/SKILL.md", ANOTHER, false),
            ],
        )?;
        let questions = install_questions(&plugin_preview(&fixture, kind, &snapshot)?);
        let [clash] = questions.clashes.as_slice() else {
            return Err(format!("one clash expected: {:?}", questions.clashes).into());
        };
        Ok(clash.both_as.as_ref().map(ToString::to_string))
    };
    assert_eq!(
        second(&git_kind("https://github.com/acme/skills")?)?.as_deref(),
        Some("skills-review")
    );
    assert_eq!(second(&plugin_kind("plugins/release-tools", None)?)?, None);
    Ok(())
}

const REVIEWER: &str = "---\nname: reviewer\ndescription: Reviews changes.\n---\nReview.\n";

fn adopt_harness_copies(fixture: &Fixture) -> Result<(), Box<dyn Error>> {
    let (_, result) = fixture.coordinator.observe_sources()?;
    fixture
        .coordinator
        .mutate(LibraryMutation::AdoptNativeResources {
            candidates: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        })?;
    Ok(())
}

#[test]
fn replace_never_leaves_an_agent_half_replaced() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let claude = fixture.home.path().join(".claude/agents/reviewer.md");
    let opencode = fixture
        .home
        .path()
        .join(".config/opencode/agents/reviewer.md");
    for copy in [&claude, &opencode] {
        fs::create_dir_all(copy.parent().ok_or("a folder")?)?;
        fs::write(copy, REVIEWER)?;
    }
    install_harness_stub(fixture.home.path(), "claude");
    install_harness_stub(fixture.home.path(), "opencode");
    adopt_harness_copies(&fixture)?;
    let agent = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.kind == ResourceKind::Agent)
        .ok_or("the copies joined one agent")?;
    let agent_id = ResourceId::try_new(agent.id.to_string())?;
    let before = resource(&fixture, &agent_id)?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let theirs = REVIEWER.replace("Review.", "Review theirs.");
    let snapshot = snapshot('a', &[("agents/reviewer.md", &theirs, false)])?;
    let incoming = |fixture: &Fixture| -> Result<
        Option<Result<ResourceId, engine::install_preview::NotReplaceable>>,
        Box<dyn Error>,
    > {
        Ok(plugin_preview(fixture, &kind, &snapshot)?.members[0]
            .preview
            .as_ref()
            .map_err(ToString::to_string)?
            .replaceable
            .clone())
    };
    assert_eq!(
        incoming(&fixture)?,
        Some(Ok(agent_id.clone())),
        "Replace is offered"
    );
    let choices = replace_every_name(&fixture, &kind, &snapshot)?;
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;

    let edited = format!("{REVIEWER}Also check the tests.\n");
    fs::write(&opencode, &edited)?;
    assert_backend_refused(
        &install_plugin(&fixture, &kind, &snapshot, reviewed),
        |error| authoring_invalid(error, "decisions", "the choice for reviewer does not fit"),
    );
    assert_eq!(
        fs::read_to_string(&claude)?,
        REVIEWER,
        "the other copy stays"
    );
    assert_eq!(
        fs::read_to_string(&opencode)?,
        edited,
        "the edited copy stays"
    );
    let after = resource(&fixture, &agent_id)?;
    assert_eq!(
        after.bundle_digest, before.bundle_digest,
        "the agent keeps its content"
    );
    assert!(
        after
            .sources
            .iter()
            .all(|source| source.status != domain::resource::SourceStatus::Missing),
        "no copy was retired: {:?}",
        after.sources
    );
    assert_eq!(
        incoming(&fixture)?,
        Some(Err(engine::install_preview::NotReplaceable::EditedIn(
            domain::harness::HarnessId::OpenCode
        ))),
        "a new review offers only Keep yours, saying where it was edited"
    );
    Ok(())
}

#[test]
fn a_replace_that_does_not_install_puts_the_copies_back() -> Result<(), Box<dyn Error>> {
    for point in [FailurePoint::CopyRetired, FailurePoint::CopiesRetired] {
        assert_a_failed_replace_puts_the_copy_back(point)?;
    }
    Ok(())
}

fn assert_a_failed_replace_puts_the_copy_back(point: FailurePoint) -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let existing = own_skill_id(&fixture)?;
    let before = resource(&fixture, &existing)?;
    let copy = fixture.home.path().join(".claude/skills/own-skill");
    fs::create_dir_all(&copy)?;
    let text = entrypoint_text(&fixture, &existing)?;
    fs::write(copy.join("SKILL.md"), &text)?;
    adopt_harness_copies(&fixture)?;
    assert_ne!(
        resource(&fixture, &existing)?.sources,
        [] as [domain::resource::NativeSourceRef; 0]
    );

    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", THEIR_OWN, false)])?;
    let choices = replace_every_name(&fixture, &kind, &snapshot)?;
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;
    let backend = SqliteLibraryBackend::new(fixture.library.path(), fixture.environment.clone());
    backend.inject_failure(point);
    let failing = test_coordinator(backend);
    let failed = failing.mutate_as(
        LibraryMutation::InstallFromUpstream {
            kind,
            snapshot: Box::new(snapshot),
            reviewed: Box::new(reviewed),
        },
        engine::operation::Actor::app(),
    );
    assert_backend_refused(&failed, |error| injected(error, point));
    assert_eq!(
        fs::read_to_string(copy.join("SKILL.md"))?,
        text,
        "the copy is back after {point:?}"
    );
    assert_eq!(
        resource(&fixture, &existing)?.bundle_digest,
        before.bundle_digest
    );
    Ok(())
}

#[test]
fn a_replace_that_committed_before_it_failed_keeps_the_new_content() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let existing = own_skill_id(&fixture)?;
    let copy = fixture.home.path().join(".claude/skills/own-skill");
    fs::create_dir_all(&copy)?;
    fs::write(copy.join("SKILL.md"), entrypoint_text(&fixture, &existing)?)?;
    adopt_harness_copies(&fixture)?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", THEIR_OWN, false)])?;
    let choices = replace_every_name(&fixture, &kind, &snapshot)?;
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;
    let backend = SqliteLibraryBackend::new(fixture.library.path(), fixture.environment.clone());
    backend.inject_failure(FailurePoint::InstallCommitted);
    let failed = test_coordinator(backend).mutate(LibraryMutation::InstallFromUpstream {
        kind,
        snapshot: Box::new(snapshot),
        reviewed: Box::new(reviewed),
    });
    assert_backend_refused(&failed, |error| {
        injected(error, FailurePoint::InstallCommitted)
    });
    assert!(entrypoint_text(&fixture, &existing)?.contains("# Theirs"));
    assert!(!copy.exists(), "the replaced copy was written back");
    Ok(())
}

#[test]
fn a_retired_copy_is_never_put_back_over_something_new() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    drop(LibraryStore::open(library.path())?);
    let backend =
        SqliteLibraryBackend::new(library.path(), installed_home_environment(home.path()));
    let folder = home.path().join(".claude/skills/own-skill");
    fs::create_dir_all(folder.join("scripts"))?;
    fs::write(folder.join("SKILL.md"), "retired")?;
    fs::write(folder.join("scripts/check.sh"), "retired")?;
    let retired = [crate::upstream::RetiredCopy::read(
        ResourceKind::Skill,
        &folder,
    )?];

    fs::remove_dir_all(&folder)?;
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("SKILL.md"), "written since")?;
    backend.put_back_retired_copies(&retired);
    assert_eq!(
        fs::read_to_string(folder.join("SKILL.md"))?,
        "written since"
    );
    assert!(!folder.join("scripts").exists(), "mixed into the new copy");

    fs::remove_dir_all(&folder)?;
    backend.put_back_retired_copies(&retired);
    assert_eq!(fs::read_to_string(folder.join("SKILL.md"))?, "retired");
    assert_eq!(
        fs::read_to_string(folder.join("scripts/check.sh"))?,
        "retired"
    );
    Ok(())
}

fn skill_kitling_also_delivered(
    fixture: &Fixture,
) -> Result<(ResourceId, PathBuf), Box<dyn Error>> {
    let existing = own_skill_id(fixture)?;
    let copy = fixture
        .home
        .path()
        .join(".config/opencode/skills/own-skill");
    fs::create_dir_all(&copy)?;
    install_harness_stub(fixture.home.path(), "opencode");
    fs::write(copy.join("SKILL.md"), entrypoint_text(fixture, &existing)?)?;
    adopt_harness_copies(fixture)?;
    let mut snapshot = load_test_snapshot(fixture.library.path())?;
    apply_harness_inventory(&mut snapshot, &fixture.environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::OpenCode && target.scope == Scope::User)
        .ok_or("no OpenCode user Target")?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::PrepareInstallPlan {
                generation: fixture.coordinator.current_generation()?,
                resource_id: existing.clone(),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(ResourceKind::Skill)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(&fixture.coordinator, &existing)?,
                targets: None,
            })?
    else {
        return Err("expected an install plan".into());
    };
    fixture.coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(plan.into_plan()),
    })?;
    let receipts = receipts_of(fixture, &existing)?;
    assert!(
        receipts.iter().any(|receipt| {
            receipt.harness == HarnessId::OpenCode
                && receipt.status == domain::installation::InstallationStatus::InSync
        }),
        "Kitling delivered the skill to OpenCode: {receipts:?}"
    );
    assert_ne!(
        resource(fixture, &existing)?.sources,
        [] as [domain::resource::NativeSourceRef; 0]
    );
    Ok((existing, copy))
}

fn receipts_of(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<Vec<domain::installation::InstallationReceipt>, Box<dyn Error>> {
    Ok(load_test_snapshot(fixture.library.path())?
        .installation_receipts
        .into_iter()
        .filter(|receipt| receipt.resource_id == *resource_id)
        .collect())
}

#[test]
fn a_replace_retires_a_copy_kitling_also_delivered() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (existing, _) = skill_kitling_also_delivered(&fixture)?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", THEIR_OWN, false)])?;
    let choices = replace_every_name(&fixture, &kind, &snapshot)?;
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;
    let (_, changed) = committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    assert_eq!(changed, std::slice::from_ref(&existing));
    assert!(entrypoint_text(&fixture, &existing)?.contains("# Theirs"));
    assert!(
        resource(&fixture, &existing)?
            .sources
            .iter()
            .all(|source| source.status == domain::resource::SourceStatus::Missing),
        "the copy left"
    );
    Ok(())
}

#[test]
fn a_replace_that_does_not_install_puts_a_delivered_copy_and_its_receipt_back()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (existing, copy) = skill_kitling_also_delivered(&fixture)?;
    let text = fs::read_to_string(copy.join("SKILL.md"))?;
    let receipts = receipts_of(&fixture, &existing)?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", THEIR_OWN, false)])?;
    let choices = replace_every_name(&fixture, &kind, &snapshot)?;
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;
    let backend = SqliteLibraryBackend::new(fixture.library.path(), fixture.environment.clone());
    backend.inject_failure(FailurePoint::CopiesRetired);
    let failing = test_coordinator(backend);
    let failed = failing.mutate_as(
        LibraryMutation::InstallFromUpstream {
            kind,
            snapshot: Box::new(snapshot),
            reviewed: Box::new(reviewed),
        },
        engine::operation::Actor::app(),
    );
    assert_backend_refused(&failed, |error| {
        injected(error, FailurePoint::CopiesRetired)
    });
    assert_eq!(
        fs::read_to_string(copy.join("SKILL.md"))?,
        text,
        "the copy is back"
    );
    assert_eq!(
        receipts_of(&fixture, &existing)?,
        receipts,
        "its receipt is back"
    );
    Ok(())
}

#[test]
fn replace_reports_the_versions_it_replaced() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let existing = own_skill_id(&fixture)?;
    let store = LibraryStore::open(fixture.library.path())?;
    let before = store.resource_head(&existing)?.ok_or("a head")?.revision_id;
    drop(store);
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", THEIR_OWN, false)])?;
    let choices = replace_every_name(&fixture, &kind, &snapshot)?;
    let reviewed = one_click_with(&fixture, &kind, &snapshot, &choices)?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::UpstreamCommitted { replaced, .. },
        ..
    } = install_plugin(&fixture, &kind, &snapshot, reviewed)?
    else {
        return Err("the install did not commit".into());
    };
    let after = LibraryStore::open(fixture.library.path())?
        .resource_head(&existing)?
        .ok_or("a head")?
        .revision_id;
    assert_ne!(before, after);
    assert_eq!(
        replaced.as_ref(),
        [engine::mutations::ReplacedRevision {
            resource_id: existing,
            previous_revision_id: before,
            revision_id: after,
        }]
    );
    Ok(())
}
