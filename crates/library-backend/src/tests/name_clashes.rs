//! One-click installs and taken names: an install answers every permission one way (Allow, or
//! Don't allow by default), so nothing waits (scripts are delivered as they are); a taken name
//! links to the same files, is skipped when the person keeps theirs, and replaces theirs as its
//! newest version when they choose Replace. Nothing installs under another name, so no clash is
//! left to answer later.

use super::upstream::{
    Fixture, committed, fixture, install_plugin, latest_origin, own_skill_id, plugin_kind,
    plugin_preview, resource, snapshot,
};
use super::*;
use domain::revision::RevisionOrigin;
use domain::trust::ApprovalKind;
use domain::upstream::{UpstreamPath, UpstreamSnapshot, UpstreamSourceKind};
use engine::install_preview::{InstallPreview, ReviewedInstall, WaitingApprovals};
use engine::one_click::{
    InstallChoices, NameAnswer, OneClickRefusal, install_questions, one_click_members,
};
use engine::upstream::{MemberChoice, ReviewedUpstream};

/// "Own skill" with other files than the fixture's own.
const THEIR_OWN: &str = "---\nname: Own skill\ndescription: Theirs.\n---\n# Theirs\n";

/// The one-click review of every member of `kind` at `snapshot` with `choices`.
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

/// The one-click review with the default choices: every permission declined, and each taken
/// name its automatic choice.
fn one_click(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    one_click_with(fixture, kind, snapshot, &InstallChoices::default())
}

/// Installs `snapshot` of `kind` in one click with `choices`; returns the new Resources.
fn install_one_click_with(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    choices: &InstallChoices,
) -> Result<Vec<ResourceId>, Box<dyn Error>> {
    let reviewed = one_click_with(fixture, kind, snapshot, choices)?;
    Ok(committed(install_plugin(fixture, kind, snapshot, reviewed)?)?.1)
}

/// Installs `snapshot` of `kind` in one click with the default choices; returns the new
/// Resources.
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

/// A plugin skill asking for `allowed-tools`, with a script.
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

/// A one-click install that does not allow permissions declines each one: nothing waits,
/// nothing is approved, and the field is left out of what harnesses receive.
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

/// A one-click install that allows permissions approves each one: nothing waits, nothing is
/// declined, and the field is delivered.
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

/// Keep yours skips the clashing member: the Library's Resource keeps its name and files, no
/// clash is recorded, nothing installs under a derived name, and the other members install.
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

/// Keeping yours of every member leaves nothing to add: said before anything is submitted.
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

/// Every taken name of `kind` at `snapshot` answered Replace.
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

/// The text of `resource_id`'s entrypoint in the Library.
fn entrypoint_text(fixture: &Fixture, resource_id: &ResourceId) -> Result<String, Box<dyn Error>> {
    let current = resource(fixture, resource_id)?;
    Ok(fs::read_to_string(
        storage::canonical_resource_root(fixture.library.path(), current.id.as_str())?
            .join(&current.entrypoint_path),
    )?)
}

/// The bundle digests every revision of `resource_id` holds.
fn revision_digests(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<Vec<String>, Box<dyn Error>> {
    Ok(LibraryStore::open(fixture.library.path())?.recoverable_bundle_digests(resource_id)?)
}

/// Replace makes the Library's own skill this member: one Resource keeps the name and its
/// identity, follows the source, and holds the incoming files as its newest version, received
/// from the source. Its earlier version stays in its history, and no clash is left to answer.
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

/// Replace switches a skill that follows another source to this one: the other source, left
/// with no member, goes, and the skill takes the incoming files.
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

/// Replace on a skill whose harness copy holds files the Library has no version of (the user
/// edited it in their harness folder): the copy is recorded as a version first, so nothing of
/// it is lost, and the replace still succeeds. The copy, now a version Kitling can give back,
/// leaves the harness folder so the skill can follow the source; delivery brings it back.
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
    let CommandResult::SourceRefresh { result, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::ObserveSources {
                generation: fixture.coordinator.current_generation()?,
                request: SourceRefreshRequest::full_scan(),
            })?
    else {
        return Err("source observation did not complete".into());
    };
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        },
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

/// Imports a folder holding `skill` as its `SKILL.md`, answering nothing.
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
    } = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::ImportFolder {
            path,
            project_id: None,
            reviewed: Box::new(ReviewedInstall {
                bundle_digest: Some(preview.bundle_digest),
                ..ReviewedInstall::default()
            }),
        },
    })?
    else {
        return Err("the folder was not imported".into());
    };
    Ok(resource_id)
}

/// A member whose name the Library has, with the same files, links to that Resource: no new
/// Resource and no clash.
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

/// A member whose name the Library has, with other files, left unanswered is skipped: nothing
/// installs under another name and the Resource that had the name keeps it. (The app always
/// asks; a source whose only member is skipped has nothing to add.)
#[test]
fn an_unanswered_taken_name_is_never_installed_under_another_name() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot(
        'a',
        &[
            ("skills/own/SKILL.md", THEIR_OWN, false),
            ("skills/notes/SKILL.md", super::upstream::NOTES, false),
        ],
    )?;
    let reviewed = one_click(&fixture, &kind, &snapshot)?;
    let own = reviewed
        .member(UpstreamPath::parse("skills/own").ok().as_ref())
        .ok_or("the taken member is reviewed")?;
    assert_eq!(own.choice, MemberChoice::Skip);
    install_plugin(&fixture, &kind, &snapshot, reviewed)?;
    assert_eq!(names(&fixture)?, ["Own skill", "release-notes"]);
    let only = snapshot_of_own()?;
    assert_eq!(
        one_click_members(
            &plugin_preview(&fixture, &kind, &only)?,
            &InstallChoices::default()
        ),
        Err(OneClickRefusal::NothingToAdd)
    );
    Ok(())
}

/// A snapshot whose only member takes the fixture's own skill's name.
fn snapshot_of_own() -> Result<UpstreamSnapshot, Box<dyn Error>> {
    snapshot('b', &[("skills/own/SKILL.md", THEIR_OWN, false)])
}

/// The agent the plugin below ships, as both harness copies hold it.
const REVIEWER: &str = "---\nname: reviewer\ndescription: Reviews changes.\n---\nReview.\n";

/// Observes the harness folders and adopts what they hold.
fn adopt_harness_copies(fixture: &Fixture) -> Result<(), Box<dyn Error>> {
    let CommandResult::SourceRefresh { result, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::ObserveSources {
                generation: fixture.coordinator.current_generation()?,
                request: SourceRefreshRequest::full_scan(),
            })?
    else {
        return Err("source observation did not complete".into());
    };
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        },
    })?;
    Ok(())
}

/// Replace on an agent with copies in two harness folders, one edited there by hand after the
/// review: the install refuses before anything leaves a harness folder, so both copies stay
/// and the agent keeps its content. A review read after the edit does not offer Replace.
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
    let refused = install_plugin(&fixture, &kind, &snapshot, reviewed)
        .map_err(Box::<dyn Error>::from)
        .and_then(|result| committed(result).map(|_| ()));
    assert!(refused.is_err(), "the install refuses");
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

/// A Replace whose install fails after the skill's harness copy left puts the copy back as it
/// was: the skill is never left without its copy and without the new files.
#[test]
fn a_replace_that_does_not_install_puts_the_copies_back() -> Result<(), Box<dyn Error>> {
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
    backend.inject_failure(FailurePoint::CopiesRetired);
    let failing = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    );
    let failed = failing.execute_as(
        LibraryCommand::Mutate {
            generation: failing.current_generation()?,
            mutation: LibraryMutation::InstallFromUpstream {
                kind,
                snapshot: Box::new(snapshot),
                reviewed: Box::new(reviewed),
            },
        },
        engine::operation::Actor::app(),
    );
    assert!(failed.is_err(), "the install fails");
    assert_eq!(
        fs::read_to_string(copy.join("SKILL.md"))?,
        text,
        "the copy is back"
    );
    assert_eq!(
        resource(&fixture, &existing)?.bundle_digest,
        before.bundle_digest
    );
    Ok(())
}

/// The Library's own skill with a copy in `OpenCode`'s folder that the person made, adopted,
/// and that Kitling then delivered to `OpenCode` in place: the one copy is both the skill's
/// source and Kitling's delivery (it has a receipt). Returns the skill and the copy's folder.
fn skill_kitling_also_delivered(
    fixture: &Fixture,
) -> Result<(ResourceId, PathBuf), Box<dyn Error>> {
    let existing = own_skill_id(fixture)?;
    let copy = fixture
        .home
        .path()
        .join(".config/opencode/skills/own-skill");
    fs::create_dir_all(&copy)?;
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
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        },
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

/// Replace on a skill whose copy Kitling also delivered (it has a receipt as well as being the
/// skill's source) goes through: the copy, still what Kitling gave, leaves with its receipt.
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

/// When that Replace does not install, the copy and Kitling's receipt for it come back.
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
    let failing = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    );
    let failed = failing.execute_as(
        LibraryCommand::Mutate {
            generation: failing.current_generation()?,
            mutation: LibraryMutation::InstallFromUpstream {
                kind,
                snapshot: Box::new(snapshot),
                reviewed: Box::new(reviewed),
            },
        },
        engine::operation::Actor::app(),
    );
    assert!(failed.is_err(), "the install fails");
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

/// Replace says, for each skill it replaced, the version it had just before the install and
/// the version the install made, both read inside the install, so Undo replace goes back to
/// exactly that one and only while the install's version is still current.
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
