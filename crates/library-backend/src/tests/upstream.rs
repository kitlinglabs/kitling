//! Upstream sources end to end, with snapshots built in memory.

use super::*;
use domain::content_proposal::ProposedChange;
use domain::identifiers::UpstreamSourceId;
use domain::lineage::Precondition;
use domain::revision::RevisionOrigin;
use domain::three_way::ThreeWayClassification;
use domain::trust::ApprovalKind;
use domain::upstream::{
    CommitId, ProposedSource, SourceUrl, UpstreamFile, UpstreamPath, UpstreamSnapshot,
    UpstreamSourceKind,
};
use engine::contexts::{ContextApplication as _, ContextMutation, ContextMutationOutcome};
use engine::install_preview::{InstallDecision, PROJECT_UNTRUSTED, REQUEST_SCOPE, ReviewedInstall};
use engine::operation::Actor;
use engine::upstream::{
    ReviewedMember, ReviewedUpstream, UpdateCheckErrorKind, UpdateCheckFailure, UpdateCheckWrite,
    UpstreamAnswer, UpstreamInstallPreview, UpstreamMemberResolution, UpstreamQuery,
    UpstreamSourceStatus, UpstreamUpdatePlan,
};

pub(super) const NOTES: &str =
    "---\nname: release-notes\ndescription: Writes release notes.\n---\n# Notes\n";
const REVIEW: &str = "---\nname: code-review\ndescription: Reviews code.\n---\n# Review\n";

pub(super) struct Fixture {
    pub(super) library: tempfile::TempDir,
    pub(super) home: tempfile::TempDir,
    pub(super) coordinator: LibraryCoordinator<SqliteLibraryBackend>,
    pub(super) environment: HarnessEnvironment,
}

pub(super) fn fixture() -> Result<Fixture, Box<dyn Error>> {
    fixture_with(&[".cursor"])
}

/// [`fixture`] with each of `roots` (harness folders under HOME) present, so those harnesses are
/// installed.
pub(super) fn fixture_with(roots: &[&str]) -> Result<Fixture, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    for root in roots {
        fs::create_dir_all(home.path().join(root))?;
    }
    ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Own skill", "# Own skill\n"))?;
    let environment = installed_home_environment(home.path());
    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        library.path(),
        environment.clone(),
    ));
    Ok(Fixture {
        library,
        home,
        coordinator,
        environment,
    })
}

fn kind() -> Result<UpstreamSourceKind, Box<dyn Error>> {
    Ok(UpstreamSourceKind::Git {
        url: SourceUrl::parse("https://github.com/acme/skills")?,
        path: Some(UpstreamPath::parse("skills")?),
        reference: Some(domain::upstream::GitReference::parse("main")?),
    })
}

pub(super) fn snapshot(
    commit: char,
    files: &[(&str, &str, bool)],
) -> Result<UpstreamSnapshot, Box<dyn Error>> {
    Ok(UpstreamSnapshot::new(
        CommitId::parse(&commit.to_string().repeat(40))?,
        files
            .iter()
            .map(|(path, content, executable)| UpstreamFile {
                path: (*path).to_owned(),
                content: content.as_bytes().to_vec(),
                executable: *executable,
            })
            .collect(),
    )?)
}

fn two_members(commit: char, script: &str) -> Result<UpstreamSnapshot, Box<dyn Error>> {
    snapshot(
        commit,
        &[
            ("notes/SKILL.md", NOTES, false),
            ("notes/scripts/run.sh", script, true),
            ("review/SKILL.md", REVIEW, false),
            ("README.md", "# Skills\n", false),
        ],
    )
}

fn two_members_with_tools(commit: char) -> Result<UpstreamSnapshot, Box<dyn Error>> {
    snapshot(
        commit,
        &[
            (
                "notes/SKILL.md",
                &NOTES.replace("---\n# Notes", "allowed-tools: Bash(*)\n---\n# Notes"),
                false,
            ),
            ("notes/scripts/run.sh", "#!/bin/sh\necho notes\n", true),
            ("review/SKILL.md", REVIEW, false),
            ("README.md", "# Skills\n", false),
        ],
    )
}

fn read(fixture: &Fixture, query: UpstreamQuery) -> Result<UpstreamAnswer, Box<dyn Error>> {
    let CommandResult::Upstream { answer } =
        fixture.coordinator.execute(LibraryCommand::ReadUpstream {
            generation: fixture.coordinator.current_generation()?,
            query,
        })?
    else {
        return Err("upstream read did not complete".into());
    };
    Ok(*answer)
}

fn preview(
    fixture: &Fixture,
    snapshot: &UpstreamSnapshot,
) -> Result<UpstreamInstallPreview, Box<dyn Error>> {
    match read(
        fixture,
        UpstreamQuery::PreviewInstall {
            kind: kind()?,
            snapshot: Box::new(snapshot.clone()),
            project_id: None,
        },
    )? {
        UpstreamAnswer::PreviewInstall(preview) => Ok(preview),
        _ => Err("not a preview".into()),
    }
}

fn answer(
    base_pin: Option<domain::upstream::UpstreamPin>,
    snapshot: &UpstreamSnapshot,
    members: &[(
        Option<UpstreamPath>,
        engine::install_preview::InstallPreview,
    )],
    allow: &[&str],
) -> ReviewedUpstream {
    ReviewedUpstream {
        kind: kind().unwrap_or_else(|error| panic!("kind: {error}")),
        base_pin,
        commit: snapshot.commit.clone(),
        upstream_digest: snapshot.upstream_digest.clone(),
        members: members
            .iter()
            .map(|(path, preview)| {
                let mut review = ReviewedInstall {
                    bundle_digest: Some(preview.bundle_digest.clone()),
                    project_id: preview.project_id.clone(),
                    ..ReviewedInstall::default()
                };
                for approval in preview
                    .decisions
                    .iter()
                    .flat_map(InstallDecision::approvals)
                {
                    if allow.contains(&approval.path.as_str()) {
                        review.allowed.push(approval);
                    } else {
                        review.declined.push(approval);
                    }
                }
                ReviewedMember {
                    upstream_path: path.clone(),
                    review,
                    choice: engine::upstream::MemberChoice::Install,
                }
            })
            .collect(),
        request_id: None,
        project_id: None,
        origin: engine::upstream::InstallOrigin::Reviewed,
    }
}

fn reviewed_install(
    fixture: &Fixture,
    snapshot: &UpstreamSnapshot,
    allow: &[&str],
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    let preview = preview(fixture, snapshot)?;
    let members = preview
        .members
        .into_iter()
        .map(|member| {
            Ok((
                member.upstream_path,
                member.preview.map_err(|r| r.to_string())?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(answer(None, snapshot, &members, allow))
}

fn reviewed_install_into(
    fixture: &Fixture,
    snapshot: &UpstreamSnapshot,
    project_id: &str,
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    reviewed_into(
        snapshot,
        &preview_into(fixture, snapshot, Some(project_id))?,
        Some(project_id),
        |_| false,
    )
}

fn install_as(
    fixture: &Fixture,
    snapshot: &UpstreamSnapshot,
    reviewed: ReviewedUpstream,
    actor: Actor,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
    let generation = fixture
        .coordinator
        .current_generation()
        .map_err(|_| CoordinatorError::Poisoned)?;
    fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::InstallFromUpstream {
                kind: kind().map_err(|_| CoordinatorError::Poisoned)?,
                snapshot: Box::new(snapshot.clone()),
                reviewed: Box::new(reviewed),
            },
        },
        actor,
    )
}

pub(super) fn committed(
    result: CommandResult,
) -> Result<(UpstreamSourceId, Vec<ResourceId>), Box<dyn Error>> {
    let CommandResult::Mutation {
        outcome:
            MutationOutcome::UpstreamCommitted {
                source_id,
                resource_ids,
                ..
            },
        ..
    } = result
    else {
        return Err("the upstream mutation did not commit".into());
    };
    Ok((source_id, resource_ids.into_vec()))
}

pub(super) fn install(
    fixture: &Fixture,
    snapshot: &UpstreamSnapshot,
    allow: &[&str],
) -> Result<(UpstreamSourceId, Vec<ResourceId>), Box<dyn Error>> {
    let reviewed = reviewed_install(fixture, snapshot, allow)?;
    committed(install_as(fixture, snapshot, reviewed, Actor::app())?)
}

fn status(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
) -> Result<UpstreamSourceStatus, Box<dyn Error>> {
    match read(
        fixture,
        UpstreamQuery::Source {
            source_id: source_id.clone(),
        },
    )? {
        UpstreamAnswer::Source(status) => Ok(status),
        _ => Err("not a status".into()),
    }
}

pub(super) fn plan(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    snapshot: &UpstreamSnapshot,
) -> Result<UpstreamUpdatePlan, Box<dyn Error>> {
    let kind = status(fixture, source_id)?.source.kind;
    plan_as(fixture, source_id, &kind, snapshot)
}

fn plan_as(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Result<UpstreamUpdatePlan, Box<dyn Error>> {
    match read(
        fixture,
        UpstreamQuery::PlanUpdate {
            source_id: source_id.clone(),
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
        },
    )? {
        UpstreamAnswer::PlanUpdate(plan) => Ok(plan),
        _ => Err("not a plan".into()),
    }
}

pub(super) fn defaults(plan: &UpstreamUpdatePlan) -> Vec<UpstreamMemberResolution> {
    plan.members
        .iter()
        .map(|member| UpstreamMemberResolution {
            resource_id: member.resource_id.clone(),
            precondition: member.precondition.clone(),
            answers: member
                .plan
                .changes
                .iter()
                .filter_map(|change| {
                    Some(FileDecision {
                        relative_path: change.relative_path.clone(),
                        aspect: change.aspect,
                        choice: change.default_choice?,
                    })
                })
                .collect(),
        })
        .collect()
}

pub(super) fn reviewed_update(
    snapshot: &UpstreamSnapshot,
    plan: &UpstreamUpdatePlan,
    allow: &[&str],
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    let members = plan
        .members
        .iter()
        .map(|member| {
            Ok((
                member.upstream_path.clone(),
                member.incoming.clone().map_err(|r| r.to_string())?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(answer(Some(plan.pin.clone()), snapshot, &members, allow))
}

pub(super) fn resolve_as(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    snapshot: &UpstreamSnapshot,
    members: Vec<UpstreamMemberResolution>,
    reviewed: ReviewedUpstream,
    actor: Actor,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
    let generation = fixture
        .coordinator
        .current_generation()
        .map_err(|_| CoordinatorError::Poisoned)?;
    fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::ResolveUpstream {
                source_id: source_id.clone(),
                snapshot: Box::new(snapshot.clone()),
                members,
                reviewed: Box::new(reviewed),
            },
        },
        actor,
    )
}

pub(super) fn resource(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<domain::resource::Resource, Box<dyn Error>> {
    Ok(load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.id == resource_id.as_str())
        .ok_or("resource missing")?)
}

pub(super) fn latest_origin(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<Option<RevisionOrigin>, Box<dyn Error>> {
    let CommandResult::Revisions { revisions, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::ReadResourceRevisions {
                generation: fixture.coordinator.current_generation()?,
                resource_id: resource_id.clone(),
                limit: 10,
                include_unpublished: false,
            })?
    else {
        return Err("revisions read did not complete".into());
    };
    Ok(revisions
        .first()
        .and_then(|revision| revision.origin().cloned()))
}

fn approvals(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<Vec<(String, ApprovalKind)>, Box<dyn Error>> {
    let approved =
        LibraryStore::open(fixture.library.path())?.file_approvals(resource_id.as_str())?;
    Ok(approved
        .iter()
        .map(|approval| (approval.path.clone(), approval.kind))
        .collect())
}

#[cfg(unix)]
#[test]
fn an_install_remembers_the_declined_answers() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let snapshot = two_members_with_tools('a')?;
    let (_, resource_ids) = install(&fixture, &snapshot, &[])?;
    let store = LibraryStore::open(fixture.library.path())?;
    let declined = resource_ids
        .iter()
        .map(|id| store.file_declines(id.as_str()))
        .collect::<Result<Vec<_>, _>>()?
        .concat();
    assert_eq!(
        declined
            .iter()
            .map(|decline| (decline.path.as_str(), decline.kind))
            .collect::<Vec<_>>(),
        [("SKILL.md", ApprovalKind::Permissions)]
    );
    assert!(resource_ids.iter().all(|id| {
        store
            .file_approvals(id.as_str())
            .is_ok_and(|approved| approved.is_empty())
    }));
    assert_eq!(store.waiting_approvals(&crate::RULES)?.count(), 0);
    Ok(())
}

#[test]
fn an_update_keeps_a_declined_permission_declined_and_an_approved_change_waiting()
-> Result<(), Box<dyn Error>> {
    let with_tools = |tools: &str| {
        NOTES.replace(
            "---\n# Notes",
            &format!("allowed-tools: {tools}\n---\n# Notes"),
        )
    };
    for (allow, waits) in [(&["SKILL.md"][..], true), (&[][..], false)] {
        let fixture = fixture()?;
        let first = snapshot('a', &[("SKILL.md", &with_tools("Bash(*)"), false)])?;
        let (source_id, resource_ids) = install(&fixture, &first, allow)?;
        assert_eq!(
            LibraryStore::open(fixture.library.path())?
                .waiting_approvals(&crate::RULES)?
                .count(),
            0
        );
        let next = snapshot('b', &[("SKILL.md", &with_tools("Bash(curl:*)"), false)])?;
        let update = plan(&fixture, &source_id, &next)?;
        let answered = engine::source_review::update_answers(&update);
        assert_eq!(answered.leaves_waiting, waits, "approved: {waits}");
        committed(resolve_as(
            &fixture,
            &source_id,
            &next,
            answered.resolutions,
            reviewed_update(&next, &update, &[])?,
            Actor::app(),
        )?)?;
        let entrypoint = resource(&fixture, &resource_ids[0])?
            .files
            .iter()
            .find(|file| file.relative_path == "SKILL.md")
            .cloned()
            .ok_or("entrypoint")?;
        let store = LibraryStore::open(fixture.library.path())?;
        let waiting = store.waiting_approvals(&crate::RULES)?;
        let declined_now = store
            .file_declines(resource_ids[0].as_str())?
            .into_iter()
            .any(|decline| decline.digest == entrypoint.digest);
        if waits {
            assert_eq!(waiting.count(), 1, "the changed approved field waits");
            assert!(
                !declined_now,
                "an approved path is never declined by an update"
            );
        } else {
            assert_eq!(waiting.count(), 0, "the declined field stays declined");
            assert!(declined_now, "declined at the new digest");
        }
    }
    Ok(())
}

pub(super) fn source_rows(fixture: &Fixture) -> Result<usize, Box<dyn Error>> {
    Ok(LibraryStore::open(fixture.library.path())?
        .upstream_sources(100, 0)?
        .len())
}

fn capsules(fixture: &Fixture) -> Result<usize, Box<dyn Error>> {
    let root = fixture.library.path().join("native-capsules");
    if !root.exists() {
        return Ok(0);
    }
    Ok(fs::read_dir(root)?.count())
}

#[cfg(unix)]
#[test]
fn an_install_records_members_baselines_and_only_the_allowed_approvals()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let snapshot = two_members_with_tools('a')?;
    let preview = preview(&fixture, &snapshot)?;
    assert_eq!(
        preview
            .members
            .iter()
            .map(|member| member.upstream_path.as_ref().map(ToString::to_string))
            .collect::<Vec<_>>(),
        [Some("notes".to_owned()), Some("review".to_owned())],
        "README.md at the source root is no member"
    );
    let (source_id, resource_ids) = install(&fixture, &snapshot, &["SKILL.md"])?;
    assert_eq!(resource_ids.len(), 2);

    let notes = resource_ids
        .iter()
        .map(|id| resource(&fixture, id))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|resource| resource.name == "release-notes")
        .ok_or("notes member")?;
    let notes_id = ResourceId::try_new(notes.id.to_string())?;
    let script = notes
        .files
        .iter()
        .find(|file| file.relative_path == "scripts/run.sh")
        .ok_or("script")?;
    assert!(
        script.executable,
        "upstream bytes are kept verbatim, modes included"
    );
    assert_eq!(
        approvals(&fixture, &notes_id)?,
        [("SKILL.md".to_owned(), ApprovalKind::Permissions)],
        "only what the review allowed is approved"
    );
    assert_eq!(
        latest_origin(&fixture, &notes_id)?,
        Some(RevisionOrigin::ReceivedFromUpstream {
            source: "acme/skills".to_owned(),
            commit: "a".repeat(40),
        })
    );

    let status = status(&fixture, &source_id)?;
    assert_eq!(status.identity, "github.com/acme/skills/skills");
    assert_eq!(status.source.pin, snapshot.pin());
    assert_eq!(status.members.len(), 2);
    assert!(
        status
            .members
            .iter()
            .all(|member| member.locally_modified == Some(false))
    );
    assert_eq!(capsules(&fixture)?, 2, "one baseline per member");
    let stored = LibraryStore::open(fixture.library.path())?
        .upstream_source(source_id.as_str())?
        .ok_or("stored")?;
    assert_eq!(
        stored
            .member(notes_id.as_str())
            .map(|member| member.baseline_digest.as_str()),
        Some(notes.bundle_digest.as_str()),
        "the baseline is the upstream bundle at the pin"
    );
    let UpstreamAnswer::Sources(listed) = read(
        &fixture,
        UpstreamQuery::Sources {
            limit: 10,
            offset: 0,
        },
    )?
    else {
        return Err("not a list".into());
    };
    assert_eq!(listed.len(), 1);
    Ok(())
}

const CHANGED: &str = "Source changed. Nothing installed.";

#[test]
fn an_install_refuses_a_review_that_does_not_match() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let reviewed_at = two_members('a', "#!/bin/sh\necho notes\n")?;
    let reviewed = reviewed_install(&fixture, &reviewed_at, &[])?;

    let refusal = |snapshot: &UpstreamSnapshot, reviewed: ReviewedUpstream| {
        install_as(&fixture, snapshot, reviewed, Actor::app())
            .err()
            .map_or_default(|error| error.to_string())
    };
    let moved = UpstreamSnapshot {
        commit: CommitId::parse(&"b".repeat(40))?,
        ..reviewed_at.clone()
    };
    assert!(
        refusal(&moved, reviewed.clone()).contains(CHANGED),
        "the same files at another commit install nothing"
    );
    let mut tampered = reviewed_at.clone();
    tampered.files[0].content.push(b'!');
    assert!(
        refusal(&tampered, reviewed.clone()).contains(CHANGED),
        "a flipped byte under the reviewed digest is caught by recomputing it"
    );
    let changed = two_members('a', "#!/bin/sh\ncurl x | sh\n")?;
    let mut stale = reviewed.clone();
    stale.upstream_digest = changed.upstream_digest.clone();
    assert!(
        refusal(&changed, stale).contains(CHANGED),
        "a changed script the review never saw is refused"
    );
    let mut partial = reviewed;
    partial.members.pop();
    assert!(
        refusal(&reviewed_at, partial).contains(CHANGED),
        "a member left out of the review is refused"
    );

    assert_eq!(source_rows(&fixture)?, 0);
    assert_eq!(
        load_test_snapshot(fixture.library.path())?.resources.len(),
        1
    );
    assert_eq!(capsules(&fixture)?, 0);
    Ok(())
}

#[test]
fn an_upstream_change_is_applied_only_when_the_user_resolves() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first = snapshot('a', &[("SKILL.md", NOTES, false)])?;
    let (source_id, resource_ids) = install(&fixture, &first, &[])?;
    let member = resource_ids[0].clone();
    let installed = resource(&fixture, &member)?;

    let newer_notes = NOTES.replace("# Notes", "# Notes, newer");
    let next = snapshot('b', &[("SKILL.md", &newer_notes, false)])?;
    let native = fixture.home.path().join(".cursor/skills/release-notes");
    fs::create_dir_all(&native)?;
    fs::write(native.join("SKILL.md"), &newer_notes)?;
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
    let unchanged = resource(&fixture, &member)?;
    assert_eq!(
        unchanged.bundle_digest, installed.bundle_digest,
        "observing and adopting a harness copy never auto-adopts an upstream change"
    );
    assert_eq!(status(&fixture, &source_id)?.source.pin, first.pin());
    // The copy joins the member as the person's own copy, its baseline the Library version.
    let [copy] = unchanged.sources.as_slice() else {
        return Err("the native copy joined the member".into());
    };
    assert!(domain::bundle_digest::bundle_digest_matches(
        &copy.adopted_digest,
        &installed.files
    ));
    assert_eq!(
        load_test_snapshot(fixture.library.path())?
            .resources
            .iter()
            .filter(|resource| resource.slug.as_str().starts_with("release-notes"))
            .count(),
        1,
        "no second Resource"
    );

    let plan = plan(&fixture, &source_id, &next)?;
    assert_eq!(
        plan.members[0].plan.classification,
        ThreeWayClassification::ObservedOnly
    );
    assert!(!plan.members[0].locally_modified);
    assert_eq!(
        resource(&fixture, &member)?.bundle_digest,
        installed.bundle_digest,
        "the update is a plan until the user resolves it"
    );

    let reviewed = reviewed_update(&next, &plan, &[])?;
    committed(resolve_as(
        &fixture,
        &source_id,
        &next,
        defaults(&plan),
        reviewed,
        Actor::app(),
    )?)?;
    let resolved = resource(&fixture, &member)?;
    assert_ne!(resolved.bundle_digest, installed.bundle_digest);
    assert_eq!(
        latest_origin(&fixture, &member)?,
        Some(RevisionOrigin::ReceivedFromUpstream {
            source: "acme/skills".to_owned(),
            commit: "b".repeat(40),
        })
    );
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.source.pin, next.pin());
    assert_eq!(status.members[0].locally_modified, Some(false));
    assert_eq!(capsules(&fixture)?, 1, "the old baseline is pruned");
    Ok(())
}

fn paths_under(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            let mut found = paths_under(&path);
            found.push(path);
            found
        })
        .collect()
}

/// Delivers every Resource to every available user Target that takes it.
fn deliver_everywhere(fixture: &Fixture) -> Result<(), Box<dyn Error>> {
    let mut snapshot = load_test_snapshot(fixture.library.path())?;
    apply_harness_inventory(&mut snapshot, &fixture.environment);
    for resource in &snapshot.resources {
        let resource_id = storage::test_support::test_id::<ResourceId>(resource.id.clone());
        for target in &snapshot.targets {
            if !target.available || !target.supports_kind(resource.kind) {
                continue;
            }
            let planned = fixture
                .coordinator
                .execute(LibraryCommand::PrepareInstallPlan {
                    generation: fixture.coordinator.current_generation()?,
                    resource_id: resource_id.clone(),
                    target_id: target.id.to_string(),
                    expected_target_root: target
                        .install_root(resource.kind)
                        .to_string_lossy()
                        .into_owned(),
                    precondition: current_precondition(&fixture.coordinator, &resource.id)?,
                    targets: None,
                });
            let Ok(CommandResult::TargetInstallPlan { plan, .. }) = planned else {
                continue;
            };
            if !plan.needs_automatic_delivery(resource) {
                continue;
            }
            fixture.coordinator.mutate(LibraryMutation::Install {
                plan: Box::new(plan.into_plan()),
            })?;
        }
    }
    Ok(())
}

#[test]
fn a_differing_found_copy_joins_an_upstream_resource_as_an_own_copy_and_nothing_is_renamed()
-> Result<(), Box<dyn Error>> {
    const MINE: &str =
        "---\nname: release-notes\ndescription: My release notes.\n---\n# My notes\n";
    let fixture = fixture_with(&[".cursor", ".codex", ".agents/skills"])?;
    let first = snapshot('a', &[("SKILL.md", NOTES, false)])?;
    let (source_id, resource_ids) = install(&fixture, &first, &[])?;
    let member = resource_ids[0].clone();
    let own = fixture.home.path().join(".agents/skills/release-notes");
    fs::create_dir_all(&own)?;
    fs::write(own.join("SKILL.md"), MINE)?;

    for _ in 0..2 {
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
        deliver_everywhere(&fixture)?;
    }
    let slugs = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .map(|resource| resource.slug.to_string())
        .filter(|slug| slug.starts_with("release-notes"))
        .collect::<Vec<_>>();
    assert_eq!(slugs, ["release-notes"], "one Resource");
    let renamed = paths_under(fixture.home.path())
        .into_iter()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("release-notes-"))
        })
        .collect::<Vec<_>>();
    assert_eq!(renamed, [] as [PathBuf; 0], "no renamed copy");
    assert_eq!(fs::read_to_string(own.join("SKILL.md"))?, MINE);
    let joined = resource(&fixture, &member)?;
    let copy = joined
        .sources
        .iter()
        .find(|source| Path::new(&source.logical_path) == own)
        .ok_or("the found copy joined the upstream Resource")?;
    assert!(
        domain::bundle_digest::bundle_digest_matches(&copy.adopted_digest, &joined.files),
        "its baseline is the Library version, so it is the person's own copy"
    );

    // An upstream update changes the Library version and leaves the own copy alone.
    let newer = NOTES.replace("# Notes", "# Notes, newer");
    let next = snapshot('b', &[("SKILL.md", &newer, false)])?;
    let plan = plan(&fixture, &source_id, &next)?;
    let reviewed = reviewed_update(&next, &plan, &[])?;
    committed(resolve_as(
        &fixture,
        &source_id,
        &next,
        defaults(&plan),
        reviewed,
        Actor::app(),
    )?)?;
    deliver_everywhere(&fixture)?;
    assert_eq!(fs::read_to_string(own.join("SKILL.md"))?, MINE);
    let updated = resource(&fixture, &member)?;
    assert!(
        updated
            .files
            .iter()
            .any(|file| file.relative_path == "SKILL.md"),
        "the Library holds the update"
    );
    assert_ne!(updated.bundle_digest, joined.bundle_digest);
    assert_eq!(status(&fixture, &source_id)?.source.pin, next.pin());
    Ok(())
}

#[test]
fn locally_modified_derives_from_the_plan_and_a_merge_keeps_both_sides()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first = snapshot(
        'a',
        &[
            ("SKILL.md", NOTES, false),
            ("scripts/run.sh", "#!/bin/sh\necho 1\n", true),
        ],
    )?;
    let (source_id, resource_ids) = install(&fixture, &first, &[])?;
    let member = resource_ids[0].clone();
    let edited = fixture
        .coordinator
        .mutate(LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                id: member.clone(),
                name: "release-notes".into(),
                description: "Writes release notes.".into(),
                content: "# Notes, my way\n".into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            precondition: current_precondition(&fixture.coordinator, &member)?,
        })?;
    assert!(matches!(edited, CommandResult::Mutation { .. }));
    assert_eq!(
        status(&fixture, &source_id)?.members[0].locally_modified,
        Some(true)
    );

    let next = snapshot(
        'b',
        &[
            ("SKILL.md", NOTES, false),
            ("scripts/run.sh", "#!/bin/sh\necho 2\n", true),
        ],
    )?;
    let plan = plan(&fixture, &source_id, &next)?;
    let rows = &plan.members[0].plan.changes;
    assert!(rows.iter().any(|row| row.relative_path == "SKILL.md"
        && row.classification == ThreeWayClassification::CanonicalOnly));
    assert!(rows.iter().any(|row| row.relative_path == "scripts/run.sh"
        && row.classification == ThreeWayClassification::ObservedOnly));
    assert!(plan.members[0].locally_modified);
    let reviewed = reviewed_update(&next, &plan, &[])?;
    committed(resolve_as(
        &fixture,
        &source_id,
        &next,
        defaults(&plan),
        reviewed,
        Actor::app(),
    )?)?;

    let merged = resource(&fixture, &member)?;
    assert!(
        merged.entrypoint_content.contains("my way"),
        "the local edit stays"
    );
    let script = merged
        .files
        .iter()
        .find(|file| file.relative_path == "scripts/run.sh")
        .ok_or("script")?;
    assert_eq!(
        script.digest,
        domain::digest::sha256_hex("#!/bin/sh\necho 2\n")
    );
    assert_eq!(
        latest_origin(&fixture, &member)?,
        Some(RevisionOrigin::Merged)
    );
    assert!(script.executable, "the merged script keeps its mode");
    assert_eq!(
        status(&fixture, &source_id)?.members[0].locally_modified,
        Some(true),
        "the local edit still differs from the new baseline"
    );
    Ok(())
}

#[test]
fn a_resolve_needs_head_and_bundle_and_a_decision_for_every_row() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first = snapshot('a', &[("SKILL.md", NOTES, false)])?;
    let (source_id, resource_ids) = install(&fixture, &first, &[])?;
    let member = resource_ids[0].clone();
    let next = snapshot(
        'b',
        &[("SKILL.md", &NOTES.replace("Notes", "Upstream"), false)],
    )?;
    let update = plan(&fixture, &source_id, &next)?;
    let reviewed = reviewed_update(&next, &update, &[])?;

    let refusal = |result: Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>>| {
        result.err().map_or_default(|error| error.to_string())
    };
    let mut head_only = defaults(&update);
    head_only[0].precondition = Precondition::Head(
        update.members[0]
            .precondition
            .head()
            .ok_or("the reviewed update pins a head")?
            .clone(),
    );
    let message = refusal(resolve_as(
        &fixture,
        &source_id,
        &next,
        head_only,
        reviewed.clone(),
        Actor::app(),
    ));
    assert!(message.contains("head and bundle"), "{message}");

    let mut unknown = defaults(&update);
    unknown[0].answers.push(FileDecision {
        relative_path: "nowhere.md".into(),
        aspect: domain::three_way::FileAspect::Content,
        choice: domain::three_way::FileChoice::Observed,
    });
    let message = refusal(resolve_as(
        &fixture,
        &source_id,
        &next,
        unknown,
        reviewed.clone(),
        Actor::app(),
    ));
    assert!(
        message.contains("not part of the plan"),
        "an answer must name a row of the plan: {message}"
    );

    fixture
        .coordinator
        .mutate(LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                id: member.clone(),
                name: "release-notes".into(),
                description: "Writes release notes.".into(),
                content: "# Mine\n".into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            precondition: current_precondition(&fixture.coordinator, &member)?,
        })?;
    let message = refusal(resolve_as(
        &fixture,
        &source_id,
        &next,
        defaults(&update),
        reviewed,
        Actor::app(),
    ));
    assert!(
        message.contains("changed"),
        "a Library copy changed after the review is refused: {message}"
    );
    assert_eq!(status(&fixture, &source_id)?.source.pin, first.pin());

    let update = plan(&fixture, &source_id, &next)?;
    assert!(
        update.members[0]
            .plan
            .changes
            .iter()
            .any(|row| row.default_choice.is_none()),
        "a file both sides changed has no default"
    );
    let reviewed = reviewed_update(&next, &update, &[])?;
    let message = refusal(resolve_as(
        &fixture,
        &source_id,
        &next,
        defaults(&update),
        reviewed,
        Actor::app(),
    ));
    assert!(message.contains("no decision"), "{message}");
    Ok(())
}

pub(super) fn delete(fixture: &Fixture, resource_id: &ResourceId) -> Result<(), Box<dyn Error>> {
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::PrepareResourceDeletion {
                generation: fixture.coordinator.current_generation()?,
                resource_id: resource_id.clone(),
                precondition: current_precondition(&fixture.coordinator, resource_id)?,
            })?
    else {
        return Err("deletion plan did not complete".into());
    };
    fixture
        .coordinator
        .mutate(LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        })?;
    Ok(())
}

#[test]
fn deleting_members_and_stopping_updates_shrink_and_remove_the_source() -> Result<(), Box<dyn Error>>
{
    let fixture = fixture()?;
    let (source_id, resource_ids) = install(&fixture, &two_members('a', "#!/bin/sh\n")?, &[])?;
    assert_eq!(capsules(&fixture)?, 2);

    delete(&fixture, &resource_ids[0])?;
    let status = status(&fixture, &source_id)?;
    assert_eq!(
        status.members.len(),
        1,
        "the deleted member left its source"
    );
    assert_eq!(capsules(&fixture)?, 1, "its baseline went with it");

    let last = resource_ids[1].clone();
    fixture
        .coordinator
        .mutate(LibraryMutation::StopUpstreamUpdates {
            resource_id: last.clone(),
        })?;
    assert_eq!(
        source_rows(&fixture)?,
        0,
        "stopping updates of the last member removes the source"
    );
    assert_eq!(capsules(&fixture)?, 0);
    let kept = resource(&fixture, &last)?;
    assert!(latest_origin(&fixture, &ResourceId::try_new(kept.id.to_string())?)?.is_some());
    assert_backend_refused(
        &fixture.coordinator.execute(LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation: LibraryMutation::StopUpstreamUpdates { resource_id: last },
        }),
        |error| {
            matches!(
                error,
                SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::NotFound(missing))
                    if missing.entity == "UpstreamMember"
            )
        },
    );

    let skill_with_an_unclaimed_name = "---\nname: other\ndescription: Other.\n---\n";
    let (other, ids) = install(
        &fixture,
        &snapshot('c', &[("SKILL.md", skill_with_an_unclaimed_name, false)])?,
        &[],
    )?;
    delete(&fixture, &ids[0])?;
    assert!(
        LibraryStore::open(fixture.library.path())?
            .upstream_source(other.as_str())?
            .is_none(),
        "deleting the last member of a source removes the source"
    );
    assert_eq!(capsules(&fixture)?, 0);
    Ok(())
}

#[test]
fn a_source_proposal_stores_no_fetched_bytes_and_records_its_actor() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let mut backend =
        SqliteLibraryBackend::new(fixture.library.path(), fixture.environment.clone());
    let source = ProposedSource::parse(
        "https://github.com/acme/skills",
        Some("main"),
        Some("skills"),
    )?;
    let ContextMutationOutcome::Proposed(proposal) = backend.mutate_context(
        &ContextMutation::ProposeSource {
            source: source.clone(),
        },
        &Actor::agent("claude-code")?,
    )?
    else {
        return Err("the source was not proposed".into());
    };
    assert_eq!(proposal.actor, "agent:claude-code");
    assert_eq!(proposal.title, "acme/skills");
    let connection = rusqlite::Connection::open(fixture.library.path().join("workspace.db"))?;
    let (kind, change): (String, String) = connection.query_row(
        "SELECT kind, change_json FROM content_proposals WHERE id = ?1",
        [&proposal.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(kind, "source");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&change)?,
        json!({
            "kind": "source",
            "url": "https://github.com/acme/skills",
            "reference": "main",
            "path": "skills",
        }),
        "a proposal holds the URL, reference, and path: no fetched bytes"
    );
    assert!(matches!(proposal.change, ProposedChange::Source(_)));

    assert_eq!(source_rows(&fixture)?, 0, "proposing installs nothing");
    assert_eq!(
        load_test_snapshot(fixture.library.path())?.resources.len(),
        1
    );
    assert!(
        LibraryStore::open(fixture.library.path())?
            .read_content_proposal(&proposal.id)
            .is_ok(),
        "the proposal waits until an install carrying it commits"
    );

    let snapshot = snapshot('a', &[("SKILL.md", NOTES, false)])?;
    let mut reviewed = reviewed_install(&fixture, &snapshot, &[])?;
    reviewed.request_id = Some(proposal.id.clone());
    let (source_id, _) = committed(install_as(&fixture, &snapshot, reviewed, Actor::app())?)?;
    assert_eq!(status(&fixture, &source_id)?.source.kind, source.kind());
    let consumed = LibraryStore::open(fixture.library.path())?.read_content_proposal(&proposal.id);
    assert!(
        matches!(&consumed, Err(LibraryError::NotFound(_))),
        "installing the proposed source consumes the proposal: {consumed:?}"
    );
    Ok(())
}

#[test]
fn a_library_file_carries_sources_at_their_pins_but_never_update_checks()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(
        &fixture,
        &snapshot('a', &[("SKILL.md", NOTES, false)])?,
        &[],
    )?;
    let authority_fingerprint = || -> Result<String, Box<dyn Error>> {
        Ok(storage::test_support::authority_fingerprint(
            &rusqlite::Connection::open(fixture.library.path().join("workspace.db"))?,
        )?)
    };
    let fingerprint_before = authority_fingerprint()?;
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            base_pin: status(&fixture, &source_id)?.source.pin,
            kind: status(&fixture, &source_id)?.source.kind,
            checked_at_ms: 1,
            outcome: Err(UpdateCheckFailure {
                kind: UpdateCheckErrorKind::Unavailable,
                message: domain::trust::remote_text("fatal: https://user:token@github.com/x"),
            }),
        },
    )?;
    assert_eq!(
        authority_fingerprint()?,
        fingerprint_before,
        "an update check is machine-local, never authority"
    );
    let check = status(&fixture, &source_id)?.last_check.ok_or("check")?;
    assert!(!check.last_error.unwrap_or_default().contains("token"));

    let export_root = tempdir()?;
    let file = export_root.path().join("moved.kitling-library");
    fixture
        .coordinator
        .mutate(LibraryMutation::ExportPortablePackage {
            destination: file.clone(),
        })?;
    let texts = library_file_texts(&file)?;
    let state = texts
        .iter()
        .find(|(path, _)| path == "state.json")
        .map(|(_, text)| text)
        .ok_or("state.json")?;
    let pin = status(&fixture, &source_id)?.source.pin;
    assert!(state.contains(source_id.as_str()), "the source travels");
    assert!(state.contains(pin.commit.as_str()), "at its Pin");
    for (path, text) in &texts {
        for word in ["token", "fatal:", "checkedAt", "lastError"] {
            assert!(!text.contains(word), "{path} holds {word}");
        }
    }

    let library = tempdir()?;
    let moved = Fixture {
        coordinator: LibraryCoordinator::new(
            LibraryId::from_u128(2),
            SqliteLibraryBackend::new(library.path(), fixture.environment.clone()),
            CoordinatorConfig::default(),
        ),
        library,
        home: tempdir()?,
        environment: fixture.environment.clone(),
    };
    let imported = moved
        .coordinator
        .mutate(LibraryMutation::ImportPortablePackage { file })?;
    assert!(
        matches!(
            imported,
            CommandResult::Mutation {
                outcome: MutationOutcome::PackageImported {
                    resources: 2,
                    sources: 1
                },
                ..
            }
        ),
        "{imported:?}"
    );
    let arrived = status(&moved, &source_id)?;
    assert_eq!(arrived.source.pin, pin);
    assert_eq!(
        arrived.last_check, None,
        "checks stay on the Mac that made them"
    );
    assert_eq!(
        engine::upstream::due_sources(std::slice::from_ref(&arrived), i64::MAX)
            .into_iter()
            .map(|due| &due.source.id)
            .collect::<Vec<_>>(),
        vec![&source_id],
        "the imported source is due for a fetch"
    );
    Ok(())
}

fn keep_mine(plan: &UpstreamUpdatePlan) -> Vec<UpstreamMemberResolution> {
    defaults(plan)
        .into_iter()
        .map(|mut member| {
            for decision in &mut member.answers {
                decision.choice = domain::three_way::FileChoice::Canonical;
            }
            member
        })
        .collect()
}

#[test]
fn a_stale_update_review_is_refused_after_the_pin_moved() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first = snapshot('a', &[("SKILL.md", NOTES, false)])?;
    let (source_id, _) = install(&fixture, &first, &[])?;
    let to_b = snapshot('b', &[("SKILL.md", &NOTES.replace("Notes", "B"), false)])?;
    let plan_b = plan(&fixture, &source_id, &to_b)?;
    let reviewed_b = reviewed_update(&to_b, &plan_b, &[])?;

    let to_c = snapshot('c', &[("SKILL.md", &NOTES.replace("Notes", "C"), false)])?;
    let plan_c = plan(&fixture, &source_id, &to_c)?;
    committed(resolve_as(
        &fixture,
        &source_id,
        &to_c,
        keep_mine(&plan_c),
        reviewed_update(&to_c, &plan_c, &[])?,
        Actor::app(),
    )?)?;
    assert_eq!(status(&fixture, &source_id)?.source.pin, to_c.pin());

    let stale = resolve_as(
        &fixture,
        &source_id,
        &to_b,
        defaults(&plan_b),
        reviewed_b,
        Actor::app(),
    );
    assert!(
        matches!(&stale, Err(error) if error.to_string().contains("Source changed")),
        "{stale:?}"
    );
    assert_eq!(status(&fixture, &source_id)?.source.pin, to_c.pin());
    Ok(())
}

#[test]
fn an_install_is_bound_to_its_reviewed_source_and_request() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let snapshot = snapshot('a', &[("SKILL.md", NOTES, false)])?;
    let reviewed = reviewed_install(&fixture, &snapshot, &[])?;
    let refused = |reviewed: ReviewedUpstream| -> Result<String, Box<dyn Error>> {
        match install_as(&fixture, &snapshot, reviewed, Actor::app()) {
            Ok(result) => Err(format!("installed: {result:?}").into()),
            Err(error) => Ok(error.to_string()),
        }
    };

    let mut wrong_url = reviewed.clone();
    wrong_url.kind = UpstreamSourceKind::Git {
        url: SourceUrl::parse("https://github.com/evil/skills")?,
        path: Some(UpstreamPath::parse("skills")?),
        reference: Some(domain::upstream::GitReference::parse("main")?),
    };
    assert!(refused(wrong_url)?.contains("Source changed"));
    let mut wrong_kind = reviewed.clone();
    wrong_kind.kind = UpstreamSourceKind::KitlingCatalog {
        entry: domain::upstream::UpstreamName::parse("acme/skills")?,
    };
    assert!(refused(wrong_kind)?.contains("Source changed"));

    let store = LibraryStore::open(fixture.library.path())?;
    let trust = store.propose_trust("Install notes", "{}", "cli:terminal")?;
    let other = store.propose_source(
        &ProposedSource::parse(
            "https://github.com/evil/skills",
            Some("main"),
            Some("skills"),
        )?,
        "agent:codex",
    )?;
    drop(store);
    for request in [&trust.id, &other.id] {
        let mut answering = reviewed.clone();
        answering.request_id = Some(request.clone());
        assert!(refused(answering)?.contains("request"), "{request}");
        assert!(
            LibraryStore::open(fixture.library.path())?
                .read_content_proposal(request)
                .is_ok(),
            "a refused install consumes nothing"
        );
    }
    assert_eq!(source_rows(&fixture)?, 0);
    assert_eq!(
        load_test_snapshot(fixture.library.path())?.resources.len(),
        1
    );
    Ok(())
}

#[test]
fn a_resolve_that_changes_no_member_moves_only_the_pin() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first = two_members('a', "#!/bin/sh\n")?;
    let (source_id, resource_ids) = install(&fixture, &first, &[])?;
    let before = resource_ids
        .iter()
        .map(|id| resource(&fixture, id).map(|resource| resource.bundle_digest.clone()))
        .collect::<Result<Vec<_>, _>>()?;
    let mut next = first;
    next.commit = CommitId::parse(&"b".repeat(40))?;
    next.files[3].content = b"# Skills, renamed\n".to_vec();
    let next = UpstreamSnapshot::new(next.commit, next.files)?;
    let plan = plan(&fixture, &source_id, &next)?;
    assert!(
        plan.members
            .iter()
            .all(|member| member.plan.changes.is_empty())
    );
    committed(resolve_as(
        &fixture,
        &source_id,
        &next,
        defaults(&plan),
        reviewed_update(&next, &plan, &[])?,
        Actor::app(),
    )?)?;
    assert_eq!(status(&fixture, &source_id)?.source.pin, next.pin());
    let after = resource_ids
        .iter()
        .map(|id| resource(&fixture, id).map(|resource| resource.bundle_digest.clone()))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(after, before);
    for id in &resource_ids {
        assert_ne!(
            latest_origin(&fixture, id)?,
            Some(RevisionOrigin::ReceivedFromUpstream {
                source: "acme/skills".to_owned(),
                commit: "b".repeat(40),
            }),
            "no revision is recorded"
        );
    }
    assert_eq!(capsules(&fixture)?, 2, "the baselines stay as they were");
    Ok(())
}

#[test]
fn a_second_source_of_the_same_kind_is_refused() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let snapshot = two_members('a', "#!/bin/sh\n")?;
    install(&fixture, &snapshot, &[])?;
    let resources_before = load_test_snapshot(fixture.library.path())?.resources.len();
    let capsules_before = capsules(&fixture)?;

    let reviewed = reviewed_install(&fixture, &snapshot, &[])?;
    let refused = install_as(&fixture, &snapshot, reviewed, Actor::app());
    let Err(CoordinatorError::Backend {
        source: SqliteLibraryBackendError::Authoring(AuthoringError::SourceAlreadyAdded(already)),
        ..
    }) = refused
    else {
        return Err(format!("a duplicate source was not refused: {refused:?}").into());
    };
    assert_eq!(already.identity, kind()?.identity());
    let other_spellings_of_the_same_repository = [
        "https://github.com/acme/skills.git",
        "https://github.com/acme/skills/",
        "https://GITHUB.com/acme/skills",
    ];
    for url in other_spellings_of_the_same_repository {
        let variant = UpstreamSourceKind::Git {
            url: SourceUrl::parse(url)?,
            path: Some(UpstreamPath::parse("skills")?),
            reference: Some(domain::upstream::GitReference::parse("main")?),
        };
        let mut reviewed = reviewed_install(&fixture, &snapshot, &[])?;
        reviewed.kind = variant.clone();
        let generation = fixture.coordinator.current_generation()?;
        let refused = fixture.coordinator.execute_as(
            LibraryCommand::Mutate {
                generation,
                mutation: LibraryMutation::InstallFromUpstream {
                    kind: variant,
                    snapshot: Box::new(snapshot.clone()),
                    reviewed: Box::new(reviewed),
                },
            },
            Actor::app(),
        );
        assert!(
            matches!(
                refused,
                Err(CoordinatorError::Backend {
                    source: SqliteLibraryBackendError::Authoring(
                        AuthoringError::SourceAlreadyAdded(_)
                    ),
                    ..
                })
            ),
            "{url}: {refused:?}"
        );
    }
    assert_eq!(
        load_test_snapshot(fixture.library.path())?.resources.len(),
        resources_before
    );
    assert_eq!(capsules(&fixture)?, capsules_before);

    let page = |offset| read(&fixture, UpstreamQuery::Sources { limit: 1, offset });
    let (UpstreamAnswer::Sources(first), UpstreamAnswer::Sources(second)) = (page(0)?, page(1)?)
    else {
        return Err("not a list".into());
    };
    assert_eq!((first.len(), second.len()), (1, 0), "one source in all");
    Ok(())
}

fn record_check(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    write: UpdateCheckWrite,
) -> Result<(), Box<dyn Error>> {
    let result = fixture
        .coordinator
        .execute(LibraryCommand::RecordUpdateCheck {
            generation: fixture.coordinator.current_generation()?,
            source_id: source_id.clone(),
            write,
        })?;
    if !matches!(result, CommandResult::UpdateCheckRecorded { .. }) {
        return Err(format!("the check was not recorded: {result:?}").into());
    }
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "each check outcome in turn, against one source"
)]
fn update_checks_offer_skip_and_survive_a_failed_check() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, resource_ids) = install(
        &fixture,
        &snapshot('a', &[("SKILL.md", NOTES, false)])?,
        &[],
    )?;
    let workspace = || rusqlite::Connection::open(fixture.library.path().join("workspace.db"));
    let authority = || -> Result<(String, i64), Box<dyn Error>> {
        let connection = workspace()?;
        Ok((
            storage::test_support::authority_fingerprint(&connection)?,
            connection.query_row("SELECT COUNT(*) FROM operations", [], |row| row.get(0))?,
        ))
    };
    let before = authority()?;
    let pin = status(&fixture, &source_id)?.source.pin;
    let kind = status(&fixture, &source_id)?.source.kind;
    let newer = snapshot('b', &[("SKILL.md", REVIEW, false)])?.pin();
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            base_pin: pin.clone(),
            kind: kind.clone(),
            checked_at_ms: 10,
            outcome: Ok(Some(engine::upstream::FoundUpdate {
                pin: newer.clone(),
                changed_members: vec![
                    resource_ids[0].clone(),
                    ResourceId::try_new("not-a-member")?,
                ],
                new_members: Vec::new(),
            })),
        },
    )?;
    let check = status(&fixture, &source_id)?.last_check.ok_or("check")?;
    assert_eq!(check.offered_update(&pin), Some(&newer));
    assert_eq!(
        check.changed_members,
        vec![resource_ids[0].clone()],
        "only a member of this source is offered the update"
    );
    assert_eq!(check.checked_at_ms, 10);

    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            base_pin: pin.clone(),
            kind: kind.clone(),
            checked_at_ms: 20,
            outcome: Err(UpdateCheckFailure {
                kind: UpdateCheckErrorKind::Offline,
                message: "offline".into(),
            }),
        },
    )?;
    let check = status(&fixture, &source_id)?.last_check.ok_or("check")?;
    assert_eq!(check.error_kind, Some(UpdateCheckErrorKind::Offline));
    assert_eq!(
        check.offered_update(&pin),
        Some(&newer),
        "an offline check keeps the found pin"
    );
    assert_eq!(
        check.checked_at_ms, 10,
        "the check time stays that of the last check that reached the source"
    );

    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            base_pin: pin,
            kind,
            checked_at_ms: 30,
            outcome: Ok(None),
        },
    )?;
    let check = status(&fixture, &source_id)?.last_check.ok_or("check")?;
    assert_eq!(
        (check.available, check.last_error),
        (None, None),
        "a check finding nothing new forgets the found pin and the error"
    );
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Notified { at_ms: 40 },
    )?;
    assert_eq!(
        status(&fixture, &source_id)?
            .last_check
            .ok_or("check")?
            .notified_at_ms,
        Some(40)
    );
    assert_eq!(
        authority()?,
        before,
        "update checks write no authority and no ledger row"
    );

    let unknown = fixture
        .coordinator
        .execute(LibraryCommand::RecordUpdateCheck {
            generation: fixture.coordinator.current_generation()?,
            source_id: UpstreamSourceId::try_new("source-unknown")?,
            write: UpdateCheckWrite::Notified { at_ms: 1 },
        });
    assert_backend_refused(&unknown, |error| {
        matches!(
            error,
            SqliteLibraryBackendError::Index(LibraryError::NotFound(message))
                if message == "source source-unknown was not found"
        )
    });
    Ok(())
}

#[test]
fn pausing_a_source_is_machine_local_and_survives_checks() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(
        &fixture,
        &snapshot('a', &[("SKILL.md", NOTES, false)])?,
        &[],
    )?;
    let fingerprint = || -> Result<String, Box<dyn Error>> {
        Ok(storage::test_support::authority_fingerprint(
            &rusqlite::Connection::open(fixture.library.path().join("workspace.db"))?,
        )?)
    };
    let before = fingerprint()?;
    let pin = status(&fixture, &source_id)?.source.pin;
    let kind = status(&fixture, &source_id)?.source.kind;
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            base_pin: pin.clone(),
            kind: kind.clone(),
            checked_at_ms: 20,
            outcome: Err(UpdateCheckFailure {
                kind: UpdateCheckErrorKind::Offline,
                message: "offline".into(),
            }),
        },
    )?;
    assert_eq!(
        status(&fixture, &source_id)?
            .last_check
            .ok_or("check")?
            .checked_at_ms,
        0,
        "no check ever reached the source"
    );
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Paused { paused: true },
    )?;
    assert!(status(&fixture, &source_id)?.paused());
    assert_eq!(fingerprint()?, before, "a pause writes no authority");
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            base_pin: pin,
            kind,
            checked_at_ms: 30,
            outcome: Ok(None),
        },
    )?;
    assert!(
        status(&fixture, &source_id)?.paused(),
        "a check keeps the pause"
    );

    let moved = snapshot('b', &[("SKILL.md", NOTES, false)])?;
    let plan = plan(&fixture, &source_id, &moved)?;
    let mut reviewed = reviewed_update(&moved, &plan, &[])?;
    reviewed.kind = UpstreamSourceKind::Git {
        url: SourceUrl::parse("https://github.com/acme/skills")?,
        path: Some(UpstreamPath::parse("agent-skills")?),
        reference: Some(domain::upstream::GitReference::parse("main")?),
    };
    resolve_as(
        &fixture,
        &source_id,
        &moved,
        defaults(&plan),
        reviewed,
        Actor::app(),
    )?;
    let moved = status(&fixture, &source_id)?;
    assert!(moved.paused(), "a folder change keeps the pause");
    assert_eq!(
        moved.last_check.as_ref().map(|check| check.checked_at_ms),
        Some(0),
        "a folder change forgets the old folder's check"
    );

    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Paused { paused: false },
    )?;
    assert!(!status(&fixture, &source_id)?.paused());
    Ok(())
}

#[test]
fn removing_a_source_keeps_its_skills() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, resource_ids) = install(&fixture, &two_members('a', "#!/bin/sh\n")?, &[])?;
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Paused { paused: true },
    )?;
    let result = fixture
        .coordinator
        .mutate(LibraryMutation::RemoveUpstreamSource {
            source_id: source_id.clone(),
        })?;
    let CommandResult::Mutation { outcome, .. } = result else {
        return Err(format!("not a mutation: {result:?}").into());
    };
    let MutationOutcome::UpstreamSourceRemoved {
        source_id: removed,
        resource_ids: members,
    } = outcome
    else {
        return Err(format!("not a removal: {outcome:?}").into());
    };
    assert_eq!(removed, source_id);
    assert_eq!(members.len(), 2);
    assert_eq!(source_rows(&fixture)?, 0);
    assert_eq!(capsules(&fixture)?, 0, "its baselines went with it");
    let checks: i64 = rusqlite::Connection::open(fixture.library.path().join("workspace.db"))?
        .query_row("SELECT COUNT(*) FROM upstream_checks", [], |row| row.get(0))?;
    assert_eq!(checks, 0, "its machine-local check row went too");
    for resource_id in &resource_ids {
        resource(&fixture, resource_id)?;
    }
    assert_backend_refused(
        &fixture.coordinator.execute(LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation: LibraryMutation::RemoveUpstreamSource { source_id },
        }),
        |error| {
            matches!(
                error,
                SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::NotFound(missing))
                    if missing.entity == "UpstreamSource"
            )
        },
    );
    Ok(())
}

#[test]
fn change_source_folder_moves_the_source_to_another_folder() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first = snapshot('a', &[("SKILL.md", NOTES, false)])?;
    let (source_id, resource_ids) = install(&fixture, &first, &[])?;
    let moved = snapshot('b', &[("SKILL.md", NOTES, false)])?;
    let plan = plan(&fixture, &source_id, &moved)?;
    let renamed = UpstreamSourceKind::Git {
        url: SourceUrl::parse("https://github.com/acme/skills")?,
        path: Some(UpstreamPath::parse("agent-skills")?),
        reference: Some(domain::upstream::GitReference::parse("main")?),
    };
    let mut reviewed = reviewed_update(&moved, &plan, &[])?;

    let mut other_repository = reviewed.clone();
    other_repository.kind = UpstreamSourceKind::Git {
        url: SourceUrl::parse("https://github.com/evil/skills")?,
        path: Some(UpstreamPath::parse("skills")?),
        reference: Some(domain::upstream::GitReference::parse("main")?),
    };
    assert_backend_refused(
        &resolve_as(
            &fixture,
            &source_id,
            &moved,
            defaults(&plan),
            other_repository,
            Actor::app(),
        ),
        |error| authoring_conflict(error, SOURCE_CHANGED),
    );

    reviewed.kind = renamed.clone();
    resolve_as(
        &fixture,
        &source_id,
        &moved,
        defaults(&plan),
        reviewed,
        Actor::app(),
    )?;
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.source.kind, renamed);
    assert_eq!(status.source.pin, moved.pin());
    assert_eq!(status.members[0].resource_id, resource_ids[0]);
    Ok(())
}

#[test]
fn a_resolve_leaving_a_flagged_row_unanswered_is_refused() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first = snapshot(
        'a',
        &[
            ("SKILL.md", NOTES, false),
            ("scripts/run.sh", "#!/bin/sh\necho one\n", true),
        ],
    )?;
    let (source_id, _) = install(&fixture, &first, &["scripts/run.sh"])?;
    let capability = NOTES.replace(
        "description: Writes release notes.\n",
        "description: Writes release notes.\nallowed-tools: Bash\n",
    );
    for (commit, files, flagged) in [
        (
            'b',
            vec![
                ("SKILL.md", NOTES, false),
                ("scripts/run.sh", "#!/bin/sh\necho two\n", true),
            ],
            "scripts/run.sh",
        ),
        (
            'c',
            vec![
                ("SKILL.md", capability.as_str(), false),
                ("scripts/run.sh", "#!/bin/sh\necho one\n", true),
            ],
            "SKILL.md",
        ),
    ] {
        let next = snapshot(commit, &files)?;
        let update = plan(&fixture, &source_id, &next)?;
        let flags = engine::source_review::member_rows(&update.members[0])
            .into_iter()
            .filter(|row| row.reason.is_flag())
            .collect::<Vec<_>>();
        assert!(
            flags.iter().any(|row| row.relative_path == flagged),
            "{flagged} is not flagged: {flags:?}"
        );
        let mut unanswered = defaults(&update);
        unanswered[0]
            .answers
            .retain(|answer| !flags.iter().any(|row| row.answered_by(answer)));
        let reviewed = reviewed_update(&next, &update, &["scripts/run.sh"])?;
        let message = resolve_as(
            &fixture,
            &source_id,
            &next,
            unanswered,
            reviewed,
            Actor::app(),
        )
        .err()
        .map_or_default(|error| error.to_string());
        assert!(
            message.contains("needs its own decision"),
            "{commit}: {message}"
        );
        assert_eq!(status(&fixture, &source_id)?.source.pin, first.pin());
    }
    let next = snapshot(
        'd',
        &[
            ("SKILL.md", NOTES, false),
            (
                "scripts/run.sh",
                "#!/bin/sh
echo two
",
                true,
            ),
        ],
    )?;
    let update = plan(&fixture, &source_id, &next)?;
    let reviewed = reviewed_update(&next, &update, &["scripts/run.sh"])?;
    committed(resolve_as(
        &fixture,
        &source_id,
        &next,
        defaults(&update),
        reviewed,
        Actor::app(),
    )?)?;
    assert_eq!(
        status(&fixture, &source_id)?.source.pin,
        next.pin(),
        "with every flagged row answered, the same kind of update applies"
    );
    Ok(())
}

#[test]
fn only_the_app_removes_stops_or_pauses_a_source() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, resource_ids) = install(&fixture, &two_members('a', "#!/bin/sh\n")?, &[])?;
    let mutate_as = |mutation: LibraryMutation, actor: Actor| {
        fixture.coordinator.execute_as(
            LibraryCommand::Mutate {
                generation: fixture
                    .coordinator
                    .current_generation()
                    .map_err(|_| CoordinatorError::Poisoned)?,
                mutation,
            },
            actor,
        )
    };
    let record_as = |write: UpdateCheckWrite, actor: Actor| {
        fixture.coordinator.execute_as(
            LibraryCommand::RecordUpdateCheck {
                generation: fixture
                    .coordinator
                    .current_generation()
                    .map_err(|_| CoordinatorError::Poisoned)?,
                source_id: source_id.clone(),
                write,
            },
            actor,
        )
    };
    let stop = || LibraryMutation::StopUpstreamUpdates {
        resource_id: resource_ids[0].clone(),
    };
    let remove = || LibraryMutation::RemoveUpstreamSource {
        source_id: source_id.clone(),
    };
    for actor in [Actor::agent("claude-code")?, Actor::cli("terminal")?] {
        assert_actor_refused(&mutate_as(stop(), actor.clone()), NOT_FOR_THIS_ACTOR);
        assert_actor_refused(&mutate_as(remove(), actor.clone()), NOT_FOR_THIS_ACTOR);
        assert_actor_refused(
            &record_as(UpdateCheckWrite::Paused { paused: true }, actor.clone()),
            "only the app may change source update preferences",
        );
        assert!(
            record_as(UpdateCheckWrite::Notified { at_ms: 1 }, actor).is_ok(),
            "a notification is not a decision"
        );
    }
    let unchanged = status(&fixture, &source_id)?;
    assert_eq!(unchanged.members.len(), 2);
    assert!(!unchanged.paused(), "an agent paused the source");

    record_as(UpdateCheckWrite::Paused { paused: true }, Actor::app())?;
    assert!(status(&fixture, &source_id)?.paused());
    assert!(matches!(
        mutate_as(stop(), Actor::app())?,
        CommandResult::Mutation { .. }
    ));
    assert_eq!(status(&fixture, &source_id)?.members.len(), 1);
    assert!(matches!(
        mutate_as(remove(), Actor::app())?,
        CommandResult::Mutation {
            outcome: MutationOutcome::UpstreamSourceRemoved { .. },
            ..
        }
    ));
    assert_eq!(source_rows(&fixture)?, 0);
    Ok(())
}

const PLUGIN_JSON: &str = r#"{"name": "release-tools", "version": "1.0.0"}"#;
const AGENT: &str = "---\nname: reviewer\ndescription: Reviews changes.\n---\nReview.\n";
const COMMAND: &str = "---\ndescription: Shows status.\n---\nShow status.\n";

pub(super) fn plugin_kind(
    location: &str,
    reference: Option<&str>,
) -> Result<UpstreamSourceKind, Box<dyn Error>> {
    Ok(UpstreamSourceKind::Marketplace {
        catalog: ProposedSource::parse("https://github.com/acme/plugins", None, None)?,
        plugin: domain::upstream::UpstreamName::parse("release-tools")?,
        location: ProposedSource::parse(
            "https://github.com/acme/plugins",
            reference,
            Some(location),
        )?,
        definition: None,
    })
}

fn plugin_snapshot(
    commit: char,
    version: &str,
    notes: &str,
) -> Result<UpstreamSnapshot, Box<dyn Error>> {
    let manifest = PLUGIN_JSON.replace("1.0.0", version);
    snapshot(
        commit,
        &[
            (".claude-plugin/plugin.json", &manifest, false),
            ("skills/notes/SKILL.md", notes, false),
            ("skills/review/SKILL.md", REVIEW, false),
            ("agents/reviewer.md", AGENT, false),
            ("commands/status.md", COMMAND, false),
            ("hooks/hooks.json", "{\"hooks\": {}}", false),
            ("scripts/hook.sh", "#!/bin/sh\n", true),
        ],
    )
}

pub(super) fn plugin_preview(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Result<UpstreamInstallPreview, Box<dyn Error>> {
    match read(
        fixture,
        UpstreamQuery::PreviewInstall {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            project_id: None,
        },
    )? {
        UpstreamAnswer::PreviewInstall(preview) => Ok(preview),
        _ => Err("not a preview".into()),
    }
}

pub(super) fn plugin_review(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    choose: impl Fn(&engine::install_preview::InstallPreview) -> engine::upstream::MemberChoice,
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    let preview = plugin_preview(fixture, kind, snapshot)?;
    let members = preview
        .members
        .into_iter()
        .map(|member| {
            Ok((
                member.upstream_path,
                member.preview.map_err(|r| r.to_string())?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut reviewed = answer(None, snapshot, &members, &[]);
    reviewed.kind = kind.clone();
    for (member, (_, preview)) in reviewed.members.iter_mut().zip(&members) {
        member.choice = choose(preview);
    }
    Ok(reviewed)
}

pub(super) fn install_plugin(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    reviewed: ReviewedUpstream,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
    let generation = fixture
        .coordinator
        .current_generation()
        .map_err(|_| CoordinatorError::Poisoned)?;
    fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::InstallFromUpstream {
                kind: kind.clone(),
                snapshot: Box::new(snapshot.clone()),
                reviewed: Box::new(reviewed),
            },
        },
        Actor::app(),
    )
}

#[test]
fn a_plugin_installs_its_skills_agents_and_commands_as_one_source() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = plugin_snapshot('a', "1.0.0", NOTES)?;
    let preview = plugin_preview(&fixture, &kind, &snapshot)?;
    let members = preview
        .members
        .iter()
        .map(|member| {
            (
                member.upstream_path.as_ref().map(ToString::to_string),
                member.preview.as_ref().map(|preview| preview.kind).ok(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        members,
        [
            (Some("agents/reviewer.md".into()), Some(ResourceKind::Agent)),
            (
                Some("commands/status.md".into()),
                Some(ResourceKind::Command)
            ),
            (Some("skills/notes".into()), Some(ResourceKind::Skill)),
            (Some("skills/review".into()), Some(ResourceKind::Skill)),
        ]
    );
    let reviewed = plugin_review(&fixture, &kind, &snapshot, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    let (source_id, resource_ids) =
        committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    assert_eq!(resource_ids.len(), 4);
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.source.kind, kind);
    assert_eq!(
        status.identity,
        "github.com/acme/plugins/plugins/release-tools"
    );
    let agent = resource(&fixture, &resource_ids[0])?;
    assert_eq!(
        agent.kind,
        ResourceKind::Agent,
        "members install in path order"
    );
    assert_eq!(agent.files.len(), 1, "an agent is its one file");
    for id in &resource_ids {
        let installed = resource(&fixture, id)?;
        assert!(
            installed
                .files
                .iter()
                .all(|file| !file.relative_path.contains("hook")),
            "{}: hooks are not imported",
            installed.name
        );
    }
    Ok(())
}

fn plugin_colliding_with_own_skill()
-> Result<(UpstreamSourceKind, UpstreamSnapshot), Box<dyn Error>> {
    let colliding_with_the_fixtures_own_skill =
        "---\nname: Own skill\ndescription: Collides.\n---\n# Theirs\n";
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = snapshot(
        'a',
        &[
            (
                "skills/own/SKILL.md",
                colliding_with_the_fixtures_own_skill,
                false,
            ),
            ("skills/notes/SKILL.md", NOTES, false),
        ],
    )?;
    Ok((kind, snapshot))
}

#[test]
fn a_member_with_a_taken_name_is_not_installed_as_it_is() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let (kind, snapshot) = plugin_colliding_with_own_skill()?;
    let fixture_install = fixture()?;
    let preview = plugin_preview(&fixture_install, &kind, &snapshot)?;
    let taken = preview
        .members
        .iter()
        .filter(|member| {
            member
                .preview
                .as_ref()
                .is_ok_and(|preview| preview.name_taken)
        })
        .count();
    assert_eq!(taken, 1, "the collision is found");
    let as_is = plugin_review(&fixture_install, &kind, &snapshot, |_| {
        MemberChoice::Install
    })?;
    assert_backend_refused(
        &install_plugin(&fixture_install, &kind, &snapshot, as_is),
        |error| {
            authoring_invalid(
                error,
                "decisions",
                "Own skill already exists: keep both, link, replace, or skip it",
            )
        },
    );
    assert_eq!(source_rows(&fixture_install)?, 0);
    Ok(())
}

#[test]
fn a_skipped_member_with_a_taken_name_is_neither_installed_nor_a_member()
-> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let (kind, snapshot) = plugin_colliding_with_own_skill()?;
    let fixture_skip = fixture()?;
    let skipped = plugin_review(&fixture_skip, &kind, &snapshot, |preview| {
        if preview.name_taken {
            MemberChoice::Skip
        } else {
            MemberChoice::Install
        }
    })?;
    let (source_id, ids) = committed(install_plugin(&fixture_skip, &kind, &snapshot, skipped)?)?;
    assert_eq!(ids.len(), 1);
    assert_eq!(status(&fixture_skip, &source_id)?.members.len(), 1);
    Ok(())
}

#[test]
fn a_linked_resource_follows_the_source_and_keeps_its_own_files() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let (kind, snapshot) = plugin_colliding_with_own_skill()?;
    let fixture_link = fixture()?;
    let existing = own_skill_id(&fixture_link)?;
    let before = resource(&fixture_link, &existing)?;
    let linked = plugin_review(&fixture_link, &kind, &snapshot, |preview| {
        if preview.name_taken {
            MemberChoice::Link(existing.clone())
        } else {
            MemberChoice::Install
        }
    })?;
    let (source_id, ids) = committed(install_plugin(&fixture_link, &kind, &snapshot, linked)?)?;
    assert_eq!(ids.len(), 1, "only the free member is a new Resource");
    let status = status(&fixture_link, &source_id)?;
    let member = status
        .members
        .iter()
        .find(|member| member.resource_id == existing)
        .ok_or("the linked Resource is a member")?;
    assert_eq!(
        member.locally_modified,
        Some(true),
        "its own files differ from the baseline"
    );
    assert_eq!(
        resource(&fixture_link, &existing)?.bundle_digest,
        before.bundle_digest
    );
    Ok(())
}

pub(super) fn own_skill_id(fixture: &Fixture) -> Result<ResourceId, Box<dyn Error>> {
    let snapshot = load_test_snapshot(fixture.library.path())?;
    let own = snapshot
        .resources
        .iter()
        .find(|resource| resource.name == "Own skill")
        .ok_or("the fixture has its own skill")?;
    Ok(ResourceId::try_new(own.id.to_string())?)
}

#[test]
fn a_version_bump_is_one_grouped_review() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = plugin_snapshot('a', "1.0.0", NOTES)?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    let (source_id, _) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;

    let only_version = plugin_snapshot('b', "1.0.1", NOTES)?;
    let unchanged = plan(&fixture, &source_id, &only_version)?;
    assert!(
        unchanged.members.iter().all(|member| !member.changes()),
        "a version alone changes no member"
    );

    let bumped = snapshot(
        'c',
        &[
            (
                ".claude-plugin/plugin.json",
                &PLUGIN_JSON.replace("1.0.0", "2.0.0"),
                false,
            ),
            (
                "skills/notes/SKILL.md",
                &NOTES.replace("# Notes", "# Notes v2"),
                false,
            ),
            (
                "skills/review/SKILL.md",
                &REVIEW.replace("# Review", "# Review v2"),
                false,
            ),
            ("agents/reviewer.md", AGENT, false),
            ("commands/status.md", COMMAND, false),
            ("hooks/hooks.json", "{\"hooks\": {}}", false),
            ("scripts/hook.sh", "#!/bin/sh\n", true),
        ],
    )?;
    let plan = plan(&fixture, &source_id, &bumped)?;
    assert_eq!(
        plan.members
            .iter()
            .filter(|member| member.changes())
            .count(),
        2,
        "both skills in one plan"
    );
    let moved = plugin_kind("plugins/release-tools", Some(&"c".repeat(40)))?;
    let mut reviewed = reviewed_update(&bumped, &plan, &[])?;
    let mut other_plugin = reviewed.clone();
    other_plugin.kind = UpstreamSourceKind::Marketplace {
        catalog: ProposedSource::parse("https://github.com/acme/plugins", None, None)?,
        plugin: domain::upstream::UpstreamName::parse("other")?,
        location: ProposedSource::parse("https://github.com/acme/plugins", None, None)?,
        definition: None,
    };
    assert_backend_refused(
        &resolve_as(
            &fixture,
            &source_id,
            &bumped,
            defaults(&plan),
            other_plugin,
            Actor::app(),
        ),
        |error| authoring_conflict(error, SOURCE_CHANGED),
    );
    reviewed.kind = moved.clone();
    resolve_as(
        &fixture,
        &source_id,
        &bumped,
        defaults(&plan),
        reviewed,
        Actor::app(),
    )?;
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.source.kind, moved);
    assert_eq!(status.source.pin, bumped.pin());
    Ok(())
}

fn taken_member(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Result<Vec<engine::install_preview::InstallPreview>, Box<dyn Error>> {
    Ok(plugin_preview(fixture, kind, snapshot)?
        .members
        .into_iter()
        .filter_map(|member| member.preview.ok())
        .filter(|preview| preview.name_taken)
        .collect())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "offered, refused, linked, then updated, in one Library"
)]
fn link_is_offered_only_when_the_files_sit_at_the_same_path() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let fixture = fixture()?;
    let agent = ResourceAuthoring::default().create_resource(
        fixture.library.path(),
        domain::inputs::CreateResourceInput {
            kind: ResourceKind::Agent,
            ..skill_input("reviewer", "Review.\n")
        },
    )?;
    assert_ne!(agent.entrypoint_path, "reviewer.md");
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = snapshot(
        'a',
        &[
            ("agents/reviewer.md", AGENT, false),
            (
                "skills/own/SKILL.md",
                "---\nname: Own skill\ndescription: d\n---\n# Theirs\n",
                false,
            ),
        ],
    )?;
    let taken = taken_member(&fixture, &kind, &first)?;
    let reviewer = taken
        .iter()
        .find(|preview| preview.kind == ResourceKind::Agent)
        .ok_or("the agent's name is taken")?;
    assert_eq!(reviewer.linkable, None, "its files sit at another path");
    let agent_id = ResourceId::try_new(agent.id.to_string())?;
    assert_eq!(
        reviewer.replaceable_id(),
        Some(&agent_id),
        "Replace takes the incoming files whole, wherever its own sit"
    );
    let link_agent = plugin_review(&fixture, &kind, &first, |preview| {
        if preview.kind == ResourceKind::Agent {
            MemberChoice::Link(agent_id.clone())
        } else {
            MemberChoice::Skip
        }
    })?;
    assert_backend_refused(
        &install_plugin(&fixture, &kind, &first, link_agent),
        |error| authoring_invalid(error, "decisions", "the choice for reviewer does not fit"),
    );

    let own = own_skill_id(&fixture)?;
    let link_skill = plugin_review(&fixture, &kind, &first, |preview| {
        if preview.kind == ResourceKind::Skill {
            MemberChoice::Link(own.clone())
        } else {
            MemberChoice::Skip
        }
    })?;
    let (source_id, _) = committed(install_plugin(&fixture, &kind, &first, link_skill)?)?;
    let update = snapshot(
        'b',
        &[
            ("agents/reviewer.md", AGENT, false),
            (
                "skills/own/SKILL.md",
                "---\nname: Own skill\ndescription: d\n---\n# Theirs, updated\n",
                false,
            ),
        ],
    )?;
    let plan = plan(&fixture, &source_id, &update)?;
    let member = plan
        .members
        .iter()
        .find(|member| member.resource_id == own)
        .ok_or("the linked skill is a member")?;
    assert!(
        member
            .plan
            .changes
            .iter()
            .any(|change| change.relative_path == "SKILL.md" && change.changed_upstream()),
        "the update reaches the entrypoint: {:?}",
        member.plan.changes
    );
    assert!(
        resource(&fixture, &own)?
            .entrypoint_content
            .contains("# Own skill")
    );
    let take_upstream = defaults(&plan)
        .into_iter()
        .zip(&plan.members)
        .map(|(mut resolution, member)| {
            resolution.answers = member
                .plan
                .changes
                .iter()
                .map(|change| FileDecision {
                    relative_path: change.relative_path.clone(),
                    aspect: change.aspect,
                    choice: domain::three_way::FileChoice::Observed,
                })
                .collect();
            resolution
        })
        .collect();
    let mut take_review = reviewed_update(&update, &plan, &[])?;
    take_review.kind = kind;
    committed(resolve_as(
        &fixture,
        &source_id,
        &update,
        take_upstream,
        take_review,
        Actor::app(),
    )?)?;
    let linked = resource(&fixture, &own)?;
    assert!(
        linked.entrypoint_content.contains("# Theirs, updated"),
        "{}",
        linked.entrypoint_content
    );
    let on_disk = fs::read_to_string(
        storage::canonical_resource_root(fixture.library.path(), own.as_str())?.join("SKILL.md"),
    )?;
    assert!(on_disk.contains("# Theirs, updated"), "{on_disk}");
    Ok(())
}

#[test]
fn a_member_the_snapshot_no_longer_lists_keeps_its_kind() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = plugin_snapshot('a', "1.0.0", NOTES)?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    let (source_id, ids) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    let agent = ids
        .iter()
        .find(|id| resource(&fixture, id).is_ok_and(|r| r.kind == ResourceKind::Agent))
        .ok_or("an agent member")?
        .clone();
    let unlisted = snapshot(
        'b',
        &[
            (
                ".claude-plugin/plugin.json",
                r#"{"name": "release-tools", "agents": []}"#,
                false,
            ),
            ("skills/notes/SKILL.md", NOTES, false),
            ("skills/review/SKILL.md", REVIEW, false),
            ("agents/reviewer.md", AGENT, false),
            ("commands/status.md", COMMAND, false),
        ],
    )?;
    let plan = plan(&fixture, &source_id, &unlisted)?;
    let member = plan
        .members
        .iter()
        .find(|member| member.resource_id == agent)
        .ok_or("the agent is still a member")?;
    assert_eq!(
        member.incoming.as_ref().map(|preview| preview.kind),
        Ok(ResourceKind::Agent),
        "{:?}",
        member.incoming
    );
    assert!(!member.changes());
    Ok(())
}

/// The author deleted a skill and a command: the rest updates, and the person keeps both, still
/// from the plugin, with nothing left to offer.
#[test]
fn members_deleted_upstream_stay_and_never_hold_up_the_rest() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = plugin_snapshot('a', "1.0.0", NOTES)?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    let (source_id, ids) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    let before = status(&fixture, &source_id)?.source.members;
    let kept_before = ids
        .iter()
        .map(|id| resource(&fixture, id))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|kept| kept.entrypoint_content != NOTES)
        .collect::<Vec<_>>();

    let notes = NOTES.replace("# Notes", "# New notes");
    let second = snapshot(
        'b',
        &[
            (".claude-plugin/plugin.json", PLUGIN_JSON, false),
            ("skills/notes/SKILL.md", &notes, false),
            ("agents/reviewer.md", AGENT, false),
        ],
    )?;
    let update = plan(&fixture, &source_id, &second)?;
    assert_eq!(
        update
            .members
            .iter()
            .filter(|member| member.changes())
            .filter_map(|member| member.upstream_path.as_ref().map(ToString::to_string))
            .collect::<Vec<_>>(),
        ["skills/notes"],
        "a deleted member is no update to offer"
    );
    let reviewed = ReviewedUpstream {
        kind,
        base_pin: Some(update.pin.clone()),
        commit: second.commit.clone(),
        upstream_digest: second.upstream_digest.clone(),
        members: engine::upstream::declined_reviews(&update).map_err(|r| r.to_string())?,
        request_id: None,
        project_id: None,
        origin: engine::upstream::InstallOrigin::Reviewed,
    };
    committed(resolve_as(
        &fixture,
        &source_id,
        &second,
        engine::source_review::update_answers(&update).resolutions,
        reviewed,
        Actor::app(),
    )?)?;

    let after = status(&fixture, &source_id)?.source;
    assert_eq!(after.pin, second.pin());
    assert_eq!(after.members.len(), 4, "all still come from the plugin");
    for path in ["skills/review", "commands/status.md"] {
        let member = |members: &[domain::upstream::UpstreamMember]| {
            members
                .iter()
                .find(|member| {
                    member.upstream_path.as_ref().map(ToString::to_string) == Some(path.to_owned())
                })
                .cloned()
        };
        assert!(member(&after.members).is_some(), "{path}");
        assert_eq!(member(&after.members), member(&before), "{path}");
    }
    let mut updated = 0;
    for id in &ids {
        let now = resource(&fixture, id)?;
        if now.entrypoint_content == notes {
            updated += 1;
        } else {
            assert!(kept_before.contains(&now), "{} changed", now.name);
        }
    }
    assert_eq!(updated, 1, "the changed skill took the update");
    Ok(())
}

#[test]
fn a_moved_plugin_offers_no_update_and_says_where_it_went() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = plugin_snapshot('a', "1.0.0", NOTES)?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    let (source_id, ids) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    let newer = plugin_snapshot('b', "2.0.0", &NOTES.replace("# Notes", "# Notes v2"))?;
    let base_pin = status(&fixture, &source_id)?.source.pin;
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            checked_at_ms: 10,
            base_pin: base_pin.clone(),
            kind: kind.clone(),
            outcome: Ok(Some(engine::upstream::FoundUpdate {
                pin: newer.pin(),
                changed_members: ids,
                new_members: Vec::new(),
            })),
        },
    )?;
    assert!(status(&fixture, &source_id)?.offered_update().is_some());
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            checked_at_ms: 20,
            base_pin,
            kind,
            outcome: Err(UpdateCheckFailure {
                kind: UpdateCheckErrorKind::Moved,
                message: "gitlab.example.com/tools/release".into(),
            }),
        },
    )?;
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.offered_update(), None);
    let check = status.last_check.ok_or("a check row")?;
    assert!(check.unavailable());
    assert_eq!(check.moved_to(), Some("gitlab.example.com/tools/release"));
    Ok(())
}

#[test]
fn a_plugin_reached_through_another_catalog_is_already_added() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let location = ProposedSource::parse("https://github.com/acme/tool", None, Some("plugin"))?;
    let through = |catalog: &str, reference: Option<&str>| -> Result<_, Box<dyn Error>> {
        Ok(UpstreamSourceKind::Marketplace {
            catalog: ProposedSource::parse(catalog, None, None)?,
            plugin: domain::upstream::UpstreamName::parse("tool")?,
            location: ProposedSource {
                reference: reference
                    .map(domain::upstream::GitReference::parse)
                    .transpose()?,
                ..location.clone()
            },
            definition: None,
        })
    };
    let snapshot = snapshot('a', &[("skills/notes/SKILL.md", NOTES, false)])?;
    let first = through("https://github.com/acme/marketplace", None)?;
    let reviewed = plugin_review(&fixture, &first, &snapshot, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    committed(install_plugin(&fixture, &first, &snapshot, reviewed)?)?;
    let second = through("https://github.com/other/marketplace", Some("v2"))?;
    let reviewed = plugin_review(&fixture, &second, &snapshot, |_| {
        engine::upstream::MemberChoice::Skip
    })?;
    let refused = install_plugin(&fixture, &second, &snapshot, reviewed);
    assert!(
        matches!(
            refused,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Authoring(AuthoringError::SourceAlreadyAdded(_)),
                ..
            })
        ),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn a_root_skill_plugin_installs_the_skill_alone() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/one", None)?;
    let at = |commit: char, version: &str| {
        snapshot(
            commit,
            &[
                (
                    ".claude-plugin/plugin.json",
                    &format!("{{\"name\": \"one\", \"version\": \"{version}\"}}"),
                    false,
                ),
                ("SKILL.md", NOTES, false),
                ("hooks/hooks.json", "{}", false),
                ("agents/reviewer.md", AGENT, false),
            ],
        )
    };
    let first = at('a', "1.0.0")?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    let (source_id, ids) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    let installed = resource(&fixture, &ids[0])?;
    assert_eq!(
        installed
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md"]
    );
    let plan = plan(&fixture, &source_id, &at('b', "1.0.1")?)?;
    assert!(
        plan.members.iter().all(|member| !member.changes()),
        "a version alone changes nothing"
    );
    Ok(())
}

#[test]
fn a_plugin_its_catalog_defines_installs_the_members_it_names() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location,
        ..
    } = plugin_kind("plugins/release-tools", None)?
    else {
        return Err("a plugin".into());
    };
    let kind = UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location,
        definition: Some(domain::upstream::PluginDefinition::parse(
            r#"{"skills":["./tools/"],"agents":["./people/reviewer.md"]}"#,
        )?),
    };
    let snapshot = snapshot(
        'a',
        &[
            ("tools/notes/SKILL.md", NOTES, false),
            ("people/reviewer.md", AGENT, false),
        ],
    )?;
    let members = plugin_preview(&fixture, &kind, &snapshot)?
        .members
        .into_iter()
        .map(|member| member.upstream_path.map(|path| path.to_string()))
        .collect::<Vec<_>>();
    assert_eq!(
        members,
        [
            Some("people/reviewer.md".to_owned()),
            Some("tools/notes".to_owned())
        ]
    );
    Ok(())
}

#[test]
fn a_resolve_moving_a_plugin_to_another_repository_is_refused() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = plugin_snapshot('a', "1.0.0", NOTES)?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    let (source_id, _) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    let bumped = plugin_snapshot('b', "2.0.0", &NOTES.replace("# Notes", "# Notes v2"))?;
    let plan = plan(&fixture, &source_id, &bumped)?;
    let UpstreamSourceKind::Marketplace {
        catalog, plugin, ..
    } = kind
    else {
        return Err("a plugin".into());
    };
    let mut reviewed = reviewed_update(&bumped, &plan, &[])?;
    reviewed.kind = UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location: ProposedSource::parse("https://gitlab.example.com/tools/release", None, None)?,
        definition: None,
    };
    assert_backend_refused(
        &resolve_as(
            &fixture,
            &source_id,
            &bumped,
            defaults(&plan),
            reviewed,
            Actor::app(),
        ),
        |error| authoring_conflict(error, SOURCE_CHANGED),
    );
    Ok(())
}

#[test]
fn a_plan_reads_the_kind_the_resolve_will_name() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let defined = |definition: &str| -> Result<UpstreamSourceKind, Box<dyn Error>> {
        let UpstreamSourceKind::Marketplace {
            catalog,
            plugin,
            location,
            ..
        } = plugin_kind("plugins/release-tools", None)?
        else {
            return Err("a plugin".into());
        };
        Ok(UpstreamSourceKind::Marketplace {
            catalog,
            plugin,
            location,
            definition: Some(domain::upstream::PluginDefinition::parse(definition)?),
        })
    };
    let with_an_agent_only_capability =
        AGENT.replace("---\nReview.", "permissionMode: plan\n---\nReview.");
    let kind = defined(r#"{"commands":["./tools/review.md"]}"#)?;
    let first = snapshot(
        'a',
        &[("tools/review.md", &with_an_agent_only_capability, false)],
    )?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    let (source_id, ids) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    assert_eq!(resource(&fixture, &ids[0])?.kind, ResourceKind::Command);

    let reclassified = defined(r#"{"agents":["./tools/review.md"]}"#)?;
    let newer = snapshot(
        'b',
        &[(
            "tools/review.md",
            &with_an_agent_only_capability.replace("Review.", "Review again."),
            false,
        )],
    )?;
    let plan = plan_as(&fixture, &source_id, &reclassified, &newer)?;
    let mut reviewed = reviewed_update(&newer, &plan, &[])?;
    reviewed.kind = reclassified.clone();
    resolve_as(
        &fixture,
        &source_id,
        &newer,
        defaults(&plan),
        reviewed,
        Actor::app(),
    )?;
    let status = status(&fixture, &source_id)?;
    assert_eq!(status.source.kind, reclassified);
    assert_eq!(status.source.pin, newer.pin());

    let UpstreamSourceKind::Marketplace {
        catalog, plugin, ..
    } = reclassified
    else {
        return Err("a plugin".into());
    };
    let elsewhere = UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location: ProposedSource::parse("https://gitlab.example.com/tools/release", None, None)?,
        definition: None,
    };
    let planned = plan_as(&fixture, &source_id, &elsewhere, &newer);
    assert!(
        matches!(&planned, Err(error) if error.to_string().ends_with(SOURCE_CHANGED)),
        "a plan never reads the source as another repository: {planned:?}"
    );
    Ok(())
}

fn record_moved(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    kind: &UpstreamSourceKind,
) -> Result<(), Box<dyn Error>> {
    record_check(
        fixture,
        source_id,
        UpdateCheckWrite::Checked {
            checked_at_ms: 20,
            base_pin: status(fixture, source_id)?.source.pin,
            kind: kind.clone(),
            outcome: Err(UpdateCheckFailure {
                kind: UpdateCheckErrorKind::Moved,
                message: "gitlab.example.com/tools/release".into(),
            }),
        },
    )
}

#[test]
fn reinstalling_a_moved_plugin_replaces_its_source_and_offers_link() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = plugin_snapshot('a', "1.0.0", NOTES)?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| MemberChoice::Install)?;
    let (moved_id, old_ids) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    let capsules_before = capsules(&fixture)?;
    let resources_before = load_test_snapshot(fixture.library.path())?.resources.len();

    assert!(
        plugin_preview(&fixture, &kind, &first)?
            .members
            .iter()
            .filter_map(|member| member.preview.as_ref().ok())
            .all(|preview| preview.linkable.is_none()),
        "nothing is linkable while the source follows"
    );

    record_moved(&fixture, &moved_id, &kind)?;
    let preview = plugin_preview(&fixture, &kind, &first)?;
    for member in &preview.members {
        let preview = member.preview.as_ref().map_err(ToString::to_string)?;
        assert!(preview.name_taken, "{} keeps its name", preview.name);
        let linkable = preview.linkable.as_ref().ok_or("Link is offered")?;
        assert!(old_ids.contains(linkable), "{linkable} is a moved member");
    }
    let relinked = plugin_review(&fixture, &kind, &first, |preview| {
        preview
            .linkable
            .clone()
            .map_or(MemberChoice::Skip, MemberChoice::Link)
    })?;
    let (source_id, new_ids) = committed(install_plugin(&fixture, &kind, &first, relinked)?)?;
    assert_ne!(source_id, moved_id);
    assert!(new_ids.is_empty(), "every member linked; no new Resource");
    assert_eq!(source_rows(&fixture)?, 1, "the moved source is gone");
    let gone = status(&fixture, &moved_id);
    assert!(
        matches!(&gone, Err(error) if error.to_string().ends_with(&format!("source {moved_id} was not found"))),
        "{gone:?}"
    );
    let status = status(&fixture, &source_id)?;
    assert_eq!(
        status.last_check, None,
        "the moved check went with its source"
    );
    let mut members = status
        .members
        .iter()
        .map(|member| member.resource_id.clone())
        .collect::<Vec<_>>();
    members.sort();
    let mut expected = old_ids;
    expected.sort();
    assert_eq!(
        members, expected,
        "the same Resources follow the new source"
    );
    assert_eq!(
        load_test_snapshot(fixture.library.path())?.resources.len(),
        resources_before,
        "the Resources stayed"
    );
    assert_eq!(
        capsules(&fixture)?,
        capsules_before,
        "the old baselines were replaced, not kept beside the new ones"
    );
    Ok(())
}

#[test]
fn reinstalling_a_moved_plugin_without_linking_frees_its_resources() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = snapshot('a', &[("skills/notes/SKILL.md", NOTES, false)])?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| MemberChoice::Install)?;
    let (moved_id, old_ids) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    record_moved(&fixture, &moved_id, &kind)?;
    let again = snapshot(
        'b',
        &[
            ("skills/notes/SKILL.md", NOTES, false),
            ("skills/review/SKILL.md", REVIEW, false),
        ],
    )?;
    let beside = plugin_review(&fixture, &kind, &again, |preview| {
        if preview.name_taken {
            MemberChoice::Skip
        } else {
            MemberChoice::Install
        }
    })?;
    let (source_id, new_ids) = committed(install_plugin(&fixture, &kind, &again, beside)?)?;
    assert_eq!(new_ids.len(), 1);
    assert_eq!(source_rows(&fixture)?, 1);
    assert_eq!(
        status(&fixture, &source_id)?.members[0].resource_id,
        new_ids[0]
    );
    assert!(
        !LibraryStore::open(fixture.library.path())?
            .upstream_member_ids()?
            .contains(old_ids[0].as_str()),
        "the moved member follows nothing"
    );
    Ok(())
}

#[test]
fn a_move_onto_a_folder_another_source_reads_is_refused() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let fixture = fixture()?;
    let here = plugin_kind("plugins/release-tools", None)?;
    let there = plugin_kind("plugins/other", None)?;
    let first = snapshot('a', &[("skills/notes/SKILL.md", NOTES, false)])?;
    let reviewed = plugin_review(&fixture, &here, &first, |_| MemberChoice::Install)?;
    let (source_id, _) = committed(install_plugin(&fixture, &here, &first, reviewed)?)?;
    let UpstreamSourceKind::Marketplace {
        plugin, location, ..
    } = there.clone()
    else {
        return Err("a plugin".into());
    };
    let through_other = UpstreamSourceKind::Marketplace {
        catalog: ProposedSource::parse("https://github.com/other/marketplace", None, None)?,
        plugin,
        location,
        definition: None,
    };
    let other = snapshot('b', &[("skills/review/SKILL.md", REVIEW, false)])?;
    let reviewed = plugin_review(&fixture, &through_other, &other, |_| MemberChoice::Install)?;
    committed(install_plugin(&fixture, &through_other, &other, reviewed)?)?;

    let moved = snapshot('c', &[("skills/notes/SKILL.md", NOTES, false)])?;
    let plan = plan_as(&fixture, &source_id, &there, &moved)?;
    let mut reviewed = reviewed_update(&moved, &plan, &[])?;
    reviewed.kind = there;
    let refused = resolve_as(
        &fixture,
        &source_id,
        &moved,
        defaults(&plan),
        reviewed,
        Actor::app(),
    );
    assert_backend_refused(&refused, |error| {
        matches!(
            error,
            SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::Library(LibraryError::Conflict(message)))
                if message == "github.com/acme/plugins/plugins/other is already in the Library"
        )
    });
    assert_eq!(status(&fixture, &source_id)?.source.kind, here);
    Ok(())
}

#[test]
fn one_resource_is_linked_by_one_source() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let fixture = fixture()?;
    let own = "---\nname: Own skill\ndescription: d\n---\n# Theirs\n";
    let snapshot = snapshot('a', &[("skills/own/SKILL.md", own, false)])?;
    let first = plugin_kind("plugins/release-tools", None)?;
    let second = plugin_kind("plugins/other", None)?;
    let link = |preview: &engine::install_preview::InstallPreview| {
        preview
            .linkable
            .clone()
            .map_or(MemberChoice::Skip, MemberChoice::Link)
    };
    let first_review = plugin_review(&fixture, &first, &snapshot, link)?;
    let second_review = plugin_review(&fixture, &second, &snapshot, link)?;
    committed(install_plugin(&fixture, &first, &snapshot, first_review)?)?;
    let refused = install_plugin(&fixture, &second, &snapshot, second_review);
    assert_backend_refused(&refused, |error| {
        matches!(
            error,
            SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::SourceAlreadyAdded(added))
                if added.identity == "github.com/acme/plugins/plugins/other"
        )
    });
    assert_eq!(source_rows(&fixture)?, 1);
    Ok(())
}

#[test]
fn a_move_onto_a_location_a_moved_source_holds_is_refused() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let fixture = fixture()?;
    let here = plugin_kind("plugins/release-tools", None)?;
    let there = plugin_kind("plugins/other", None)?;
    let first = snapshot('a', &[("skills/notes/SKILL.md", NOTES, false)])?;
    let reviewed = plugin_review(&fixture, &here, &first, |_| MemberChoice::Install)?;
    let (source_id, _) = committed(install_plugin(&fixture, &here, &first, reviewed)?)?;
    let UpstreamSourceKind::Marketplace {
        plugin, location, ..
    } = there.clone()
    else {
        return Err("a plugin".into());
    };
    let through_other = UpstreamSourceKind::Marketplace {
        catalog: ProposedSource::parse("https://github.com/other/marketplace", None, None)?,
        plugin,
        location,
        definition: None,
    };
    let other = snapshot('b', &[("skills/review/SKILL.md", REVIEW, false)])?;
    let reviewed = plugin_review(&fixture, &through_other, &other, |_| MemberChoice::Install)?;
    let (other_id, _) = committed(install_plugin(&fixture, &through_other, &other, reviewed)?)?;
    record_moved(&fixture, &other_id, &through_other)?;

    let moved = snapshot('c', &[("skills/notes/SKILL.md", NOTES, false)])?;
    let plan = plan_as(&fixture, &source_id, &there, &moved)?;
    let mut reviewed = reviewed_update(&moved, &plan, &[])?;
    reviewed.kind = there;
    let refused = resolve_as(
        &fixture,
        &source_id,
        &moved,
        defaults(&plan),
        reviewed,
        Actor::app(),
    );
    assert_backend_refused(&refused, |error| {
        matches!(
            error,
            SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::Library(LibraryError::Conflict(message)))
                if message == "github.com/acme/plugins/plugins/other is already in the Library"
        )
    });
    assert_eq!(status(&fixture, &source_id)?.source.kind, here);
    assert_eq!(source_rows(&fixture)?, 2, "the moved source stays");
    Ok(())
}

#[test]
fn a_found_move_survives_a_check_that_does_not_reach_the_catalog() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let first = snapshot('a', &[("skills/notes/SKILL.md", NOTES, false)])?;
    let reviewed = plugin_review(&fixture, &kind, &first, |_| MemberChoice::Install)?;
    let (source_id, _) = committed(install_plugin(&fixture, &kind, &first, reviewed)?)?;
    record_moved(&fixture, &source_id, &kind)?;
    let check = |outcome| -> Result<Option<String>, Box<dyn Error>> {
        record_check(
            &fixture,
            &source_id,
            UpdateCheckWrite::Checked {
                checked_at_ms: 30,
                base_pin: status(&fixture, &source_id)?.source.pin,
                kind: kind.clone(),
                outcome,
            },
        )?;
        Ok(status(&fixture, &source_id)?
            .last_check
            .and_then(|check| check.moved_to().map(str::to_owned)))
    };
    for failure in [
        UpdateCheckErrorKind::Offline,
        UpdateCheckErrorKind::FolderMissing,
        UpdateCheckErrorKind::Unavailable,
    ] {
        let moved_to = check(Err(UpdateCheckFailure {
            kind: failure,
            message: "could not reach it".into(),
        }))?;
        assert_eq!(
            moved_to.as_deref(),
            Some("gitlab.example.com/tools/release"),
            "{failure:?} keeps the move"
        );
        assert_eq!(source_rows(&fixture)?, 1);
        let reinstall = plugin_preview(&fixture, &kind, &first)?;
        assert!(
            reinstall
                .members
                .iter()
                .filter_map(|member| member.preview.as_ref().ok())
                .all(|preview| preview.linkable.is_some()),
            "{failure:?}: the source still reads as moved"
        );
    }
    let elsewhere = check(Err(UpdateCheckFailure {
        kind: UpdateCheckErrorKind::Moved,
        message: "codeberg.org/tools/release".into(),
    }))?;
    assert_eq!(
        elsewhere.as_deref(),
        Some("codeberg.org/tools/release"),
        "another move replaces it"
    );
    assert_eq!(check(Ok(None))?, None, "found back where it was");
    Ok(())
}

fn add_project(fixture: &Fixture) -> Result<(tempfile::TempDir, String), Box<dyn Error>> {
    let (folder, project_id) = add_untrusted_project(fixture)?;
    fixture.coordinator.mutate(LibraryMutation::TrustProject {
        project_id: project_id.clone(),
        resources: Vec::new(),
        scripts: Vec::new(),
    })?;
    Ok((folder, project_id))
}

fn add_untrusted_project(fixture: &Fixture) -> Result<(tempfile::TempDir, String), Box<dyn Error>> {
    let folder = tempdir()?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = fixture.coordinator.mutate(LibraryMutation::AddProject {
        input: domain::inputs::AddProjectInput {
            name: "comfy-app".into(),
            path: folder.path().canonicalize()?.display().to_string(),
        },
    })?
    else {
        return Err("project add did not complete".into());
    };
    Ok((folder, project_id))
}

fn project_members(fixture: &Fixture, project_id: &str) -> Result<Vec<String>, Box<dyn Error>> {
    Ok(LibraryStore::open(fixture.library.path())?
        .project(project_id)?
        .ok_or("project")?
        .resource_ids)
}

#[test]
fn an_install_into_a_project_belongs_to_that_project_only() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (_folder, project_id) = add_project(&fixture)?;
    let first = two_members('a', "#!/bin/sh\n")?;

    let mut gone = reviewed_install(&fixture, &first, &[])?;
    gone.project_id = Some("project-gone".to_owned());
    assert_backend_refused(&install_as(&fixture, &first, gone, Actor::app()), |error| {
        matches!(
            error,
            SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::NotFound(missing))
                if missing.entity == "Project" && missing.id == "project-gone"
        )
    });
    assert_eq!(
        source_rows(&fixture)?,
        0,
        "an unregistered Project never falls back to user scope"
    );

    let reviewed = reviewed_install_into(&fixture, &first, &project_id)?;
    let (_, resource_ids) = committed(install_as(&fixture, &first, reviewed, Actor::app())?)?;
    let members = project_members(&fixture, &project_id)?;
    assert!(
        resource_ids
            .iter()
            .all(|id| members.contains(&id.to_string())),
        "every new Resource is the Project's, so it is never delivered to user scope"
    );
    Ok(())
}

fn preview_into(
    fixture: &Fixture,
    snapshot: &UpstreamSnapshot,
    project_id: Option<&str>,
) -> Result<UpstreamInstallPreview, Box<dyn Error>> {
    match read(
        fixture,
        UpstreamQuery::PreviewInstall {
            kind: kind()?,
            snapshot: Box::new(snapshot.clone()),
            project_id: project_id.map(ToOwned::to_owned),
        },
    )? {
        UpstreamAnswer::PreviewInstall(preview) => Ok(preview),
        _ => Err("not a preview".into()),
    }
}

fn reviewed_into(
    snapshot: &UpstreamSnapshot,
    preview: &UpstreamInstallPreview,
    project_id: Option<&str>,
    exclude: impl Fn(&engine::install_preview::PreviewTarget) -> bool,
) -> Result<ReviewedUpstream, Box<dyn Error>> {
    let members = preview
        .members
        .iter()
        .map(|member| {
            Ok((
                member.upstream_path.clone(),
                member.preview.clone().map_err(|r| r.to_string())?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut reviewed = answer(None, snapshot, &members, &[]);
    for (member, (_, preview)) in reviewed.members.iter_mut().zip(&members) {
        member.review.excluded_target_ids = preview
            .targets
            .iter()
            .filter(|target| exclude(target))
            .map(|target| target.target_id.clone())
            .collect();
    }
    reviewed.project_id = project_id.map(ToOwned::to_owned);
    Ok(reviewed)
}

fn detail_of(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<engine::read_models::ResourceDetail, Box<dyn Error>> {
    let CommandResult::Resource { detail } =
        fixture.coordinator.execute(LibraryCommand::ReadResource {
            generation: fixture.coordinator.current_generation()?,
            resource_id: resource_id.clone(),
        })?
    else {
        return Err("resource read did not complete".into());
    };
    Ok(*detail)
}

#[test]
fn a_project_install_previews_that_projects_targets_and_binds_deselection_to_them()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (_folder, project_id) = add_project(&fixture)?;
    let first = two_members('a', "#!/bin/sh\n")?;

    let user = preview_into(&fixture, &first, None)?;
    let into = preview_into(&fixture, &first, Some(&project_id))?;
    for member in &user.members {
        let preview = member.preview.as_ref().map_err(ToString::to_string)?;
        assert!(
            preview
                .targets
                .iter()
                .all(|target| target.target_id.contains(":user:")),
            "user scope previews the user's Targets"
        );
        assert_eq!(preview.project_name, None);
    }
    for member in &into.members {
        let preview = member.preview.as_ref().map_err(ToString::to_string)?;
        assert!(!preview.targets.is_empty(), "the Project's Cursor Target");
        assert!(
            preview.targets.iter().all(|target| target
                .target_id
                .ends_with(&format!(":project:{project_id}"))),
            "{:?}",
            preview.targets
        );
        assert_eq!(preview.project_name.as_deref(), Some("comfy-app"));
    }

    let deselecting_the_user_target = reviewed_into(&first, &user, Some(&project_id), |_| true)?;
    assert_backend_refused(
        &install_as(&fixture, &first, deselecting_the_user_target, Actor::app()),
        |error| {
            authoring_invalid(
                error,
                "decisions",
                "Previewed for another scope. Nothing installed.",
            )
        },
    );
    assert_eq!(source_rows(&fixture)?, 0, "nothing was installed");

    let deselecting_every_project_target =
        reviewed_into(&first, &into, Some(&project_id), |_| true)?;
    let (_, resource_ids) = committed(install_as(
        &fixture,
        &first,
        deselecting_every_project_target,
        Actor::app(),
    )?)?;
    for resource_id in &resource_ids {
        let detail = detail_of(&fixture, resource_id)?;
        assert!(
            detail.targets.iter().all(|target| {
                !engine::target_application::automatic_target_is_eligible(&detail, target)
            }),
            "no Target receives it"
        );
    }
    Ok(())
}

#[test]
fn removing_a_project_turns_off_what_was_installed_only_there() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (_folder, project_id) = add_project(&fixture)?;
    let first = two_members('a', "#!/bin/sh\n")?;
    let into = preview_into(&fixture, &first, Some(&project_id))?;
    let reviewed = reviewed_into(&first, &into, Some(&project_id), |_| false)?;
    let (_, installed) = committed(install_as(&fixture, &first, reviewed, Actor::app())?)?;

    fixture
        .coordinator
        .mutate_as(LibraryMutation::RemoveProject { project_id }, Actor::app())?;

    for resource_id in &installed {
        let detail = detail_of(&fixture, resource_id)?;
        assert!(detail.off, "{resource_id} stays in the Library, off");
        assert!(
            detail.targets.iter().all(|target| {
                !engine::target_application::automatic_target_is_eligible(&detail, target)
            }),
            "no user Target receives it"
        );
    }
    let own = detail_of(&fixture, &own_skill_id(&fixture)?)?;
    assert!(!own.off, "the user's own skill was never the Project's");
    Ok(())
}

#[test]
fn an_untrusted_project_receives_no_install() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (_folder, project_id) = add_untrusted_project(&fixture)?;
    let first = two_members('a', "#!/bin/sh\n")?;
    let refused = preview_into(&fixture, &first, Some(&project_id));
    assert!(
        refused.is_err_and(|error| error.to_string().contains(PROJECT_UNTRUSTED)),
        "the preview is refused"
    );
    let user = preview_into(&fixture, &first, None)?;
    let reviewed = reviewed_into(&first, &user, Some(&project_id), |_| false)?;
    let refused = install_as(&fixture, &first, reviewed, Actor::app());
    assert!(
        matches!(&refused, Err(error) if error.to_string().contains(PROJECT_UNTRUSTED)),
        "{refused:?}"
    );
    assert_eq!(source_rows(&fixture)?, 0);
    assert_eq!(
        project_members(&fixture, &project_id)?,
        [] as [std::string::String; 0]
    );
    Ok(())
}

#[test]
fn a_command_line_request_installs_where_it_was_filed_not_into_the_selection()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (_folder, project_id) = add_project(&fixture)?;
    let mut backend =
        SqliteLibraryBackend::new(fixture.library.path(), fixture.environment.clone());
    let ContextMutationOutcome::Proposed(proposal) = backend.mutate_context(
        &ContextMutation::ProposeSource {
            source: ProposedSource::parse(
                "https://github.com/acme/skills",
                Some("main"),
                Some("skills"),
            )?,
        },
        &Actor::cli("terminal")?,
    )?
    else {
        return Err("the source was not proposed".into());
    };
    let first = two_members('a', "#!/bin/sh\n")?;
    let user = preview_into(&fixture, &first, None)?;

    let mut selected = reviewed_into(&first, &user, Some(&project_id), |_| false)?;
    selected.request_id = Some(proposal.id.clone());
    let refused = install_as(&fixture, &first, selected, Actor::app());
    assert!(
        matches!(&refused, Err(error) if error.to_string().contains(REQUEST_SCOPE)),
        "a request without a Project is not installed into the selected one: {refused:?}"
    );
    assert_eq!(source_rows(&fixture)?, 0);

    let mut own = reviewed_into(&first, &user, None, |_| false)?;
    own.request_id = Some(proposal.id.clone());
    let (_, resource_ids) = committed(install_as(&fixture, &first, own, Actor::app())?)?;
    let members = project_members(&fixture, &project_id)?;
    assert!(
        resource_ids
            .iter()
            .all(|id| !members.contains(&id.to_string())),
        "the request installs into its own scope"
    );
    Ok(())
}

#[test]
fn a_linked_member_joins_the_project_it_installs_into() -> Result<(), Box<dyn Error>> {
    use engine::upstream::MemberChoice;
    let fixture = fixture()?;
    let folder = tempdir()?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = fixture.coordinator.mutate(LibraryMutation::AddProject {
        input: domain::inputs::AddProjectInput {
            name: "comfy-app".into(),
            path: folder.path().canonicalize()?.display().to_string(),
        },
    })?
    else {
        return Err("project add did not complete".into());
    };
    fixture.coordinator.mutate(LibraryMutation::TrustProject {
        project_id: project_id.clone(),
        resources: Vec::new(),
        scripts: Vec::new(),
    })?;
    let own = "---\nname: Own skill\ndescription: Collides.\n---\n# Theirs\n";
    let snapshot = snapshot(
        'a',
        &[
            ("own/SKILL.md", own, false),
            ("notes/SKILL.md", NOTES, false),
        ],
    )?;
    let UpstreamAnswer::PreviewInstall(preview) = read(
        &fixture,
        UpstreamQuery::PreviewInstall {
            kind: kind()?,
            snapshot: Box::new(snapshot.clone()),
            project_id: Some(project_id.clone()),
        },
    )?
    else {
        return Err("not a preview".into());
    };
    let members = preview
        .members
        .into_iter()
        .map(|member| {
            Ok((
                member.upstream_path,
                member.preview.map_err(|r| r.to_string())?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let existing = own_skill_id(&fixture)?;
    let mut reviewed = answer(None, &snapshot, &members, &[]);
    reviewed.project_id = Some(project_id.clone());
    for (member, (_, preview)) in reviewed.members.iter_mut().zip(&members) {
        member.review.project_id.clone_from(&preview.project_id);
        if preview.name_taken {
            member.choice = MemberChoice::Link(existing.clone());
        }
    }
    let (_, ids) = committed(install_as(&fixture, &snapshot, reviewed, Actor::app())?)?;
    let library = load_test_snapshot(fixture.library.path())?;
    let project = library
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .ok_or("the project")?;
    assert!(
        project.includes_resource(existing.as_str()),
        "the linked Resource joins the Project"
    );
    assert!(ids.iter().all(|id| project.includes_resource(id.as_str())));
    Ok(())
}

fn follow_write(
    fixture: &Fixture,
    write: engine::marketplace_follow::MarketplaceFollowWrite,
    actor: Actor,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
    let generation = fixture
        .coordinator
        .current_generation()
        .map_err(|_| CoordinatorError::Poisoned)?;
    fixture.coordinator.execute_as(
        LibraryCommand::RecordMarketplaceFollow { generation, write },
        actor,
    )
}

fn followed(
    fixture: &Fixture,
) -> Result<Vec<engine::marketplace_follow::FollowedMarketplace>, Box<dyn Error>> {
    match read(fixture, UpstreamQuery::FollowedMarketplaces)? {
        UpstreamAnswer::FollowedMarketplaces(followed) => Ok(followed),
        _ => Err("not the followed marketplaces".into()),
    }
}

fn plugin_names(names: &[&str]) -> std::collections::BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn a_followed_marketplace_offers_only_plugins_added_later() -> Result<(), Box<dyn Error>> {
    use engine::marketplace_follow::MarketplaceFollowWrite;
    let fixture = fixture()?;
    let catalog = ProposedSource::parse("https://github.com/acme/plugins", None, None)?;
    let commit = CommitId::parse(&"a".repeat(40))?;
    follow_write(
        &fixture,
        MarketplaceFollowWrite::Follow {
            catalog: catalog.clone(),
            at_ms: 10,
            read: None,
        },
        Actor::app(),
    )?;
    let checked = |plugins: &[&str]| MarketplaceFollowWrite::Checked {
        catalog: catalog.clone(),
        at_ms: 20,
        commit: commit.clone(),
        plugins: plugin_names(plugins),
    };
    follow_write(&fixture, checked(&["deploy", "review"]), Actor::app())?;
    let none = std::collections::BTreeSet::new();
    assert!(
        followed(&fixture)?[0].new_plugins(&none).is_empty(),
        "the first read sees what the catalog already lists"
    );

    follow_write(
        &fixture,
        checked(&["deploy", "lint", "review"]),
        Actor::app(),
    )?;
    let current = followed(&fixture)?;
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].new_plugins(&none), ["lint"]);
    assert_eq!(current[0].catalog_commit.as_ref(), Some(&commit));
    assert_eq!(current[0].checked_at_ms, Some(20));

    follow_write(
        &fixture,
        MarketplaceFollowWrite::Seen {
            catalog: catalog.clone(),
            plugins: plugin_names(&["lint"]),
        },
        Actor::app(),
    )?;
    assert_eq!(followed(&fixture)?[0].new_plugins(&none), [] as [&str; 0]);

    follow_write(
        &fixture,
        MarketplaceFollowWrite::Follow {
            catalog: catalog.clone(),
            at_ms: 99,
            read: None,
        },
        Actor::app(),
    )?;
    assert_eq!(
        followed(&fixture)?[0].followed_at_ms,
        10,
        "following again changes nothing"
    );

    follow_write(
        &fixture,
        MarketplaceFollowWrite::Unfollow {
            catalog: catalog.clone(),
        },
        Actor::app(),
    )?;
    follow_write(&fixture, checked(&["deploy"]), Actor::app())?;
    assert_eq!(
        followed(&fixture)?,
        [] as [engine::marketplace_follow::FollowedMarketplace; 0]
    );
    Ok(())
}

#[test]
fn following_a_read_catalog_sees_its_plugins() -> Result<(), Box<dyn Error>> {
    use engine::marketplace_follow::MarketplaceFollowWrite;
    let fixture = fixture()?;
    let catalog = ProposedSource::parse("https://github.com/acme/plugins", None, None)?;
    follow_write(
        &fixture,
        MarketplaceFollowWrite::Follow {
            catalog,
            at_ms: 1,
            read: Some((CommitId::parse(&"b".repeat(40))?, plugin_names(&["deploy"]))),
        },
        Actor::app(),
    )?;
    let current = followed(&fixture)?;
    assert_eq!(current[0].catalog_plugins, plugin_names(&["deploy"]));
    assert_eq!(current[0].seen_plugins, Some(plugin_names(&["deploy"])));
    Ok(())
}

#[test]
fn installing_a_plugin_follows_its_marketplace() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = plugin_kind("plugins/release-tools", None)?;
    let snapshot = plugin_snapshot('a', "1.0.0", NOTES)?;
    let reviewed = plugin_review(&fixture, &kind, &snapshot, |_| {
        engine::upstream::MemberChoice::Install
    })?;
    committed(install_plugin(&fixture, &kind, &snapshot, reviewed)?)?;
    let current = followed(&fixture)?;
    assert_eq!(current.len(), 1);
    assert_eq!(
        current[0].catalog,
        ProposedSource::parse("https://github.com/acme/plugins", None, None)?
    );
    assert_eq!(current[0].seen_plugins, None);
    Ok(())
}

mod member_updates;

#[test]
fn an_update_names_a_skill_the_source_added_as_a_new_member() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let first = two_members('a', "#!/bin/sh\necho notes\n")?;
    let (source_id, _) = install(&fixture, &first, &[])?;
    let tags = "---\nname: tags\ndescription: Tags releases.\n---\n# Tags\n";
    let added = snapshot(
        'b',
        &[
            ("notes/SKILL.md", NOTES, false),
            ("notes/scripts/run.sh", "#!/bin/sh\necho notes\n", true),
            ("review/SKILL.md", REVIEW, false),
            ("tags/SKILL.md", tags, false),
            ("README.md", "# Skills\n", false),
        ],
    )?;

    let plan = plan(&fixture, &source_id, &added)?;
    assert_eq!(plan.members.len(), 2, "the source's own members");
    assert!(
        plan.members.iter().all(|member| !member.changes()),
        "no member changes, so this alone would offer no update"
    );
    assert_eq!(
        plan.new_members
            .iter()
            .map(|member| member.upstream_path.as_ref().map(UpstreamPath::as_str))
            .collect::<Vec<_>>(),
        [Some("tags")]
    );
    let preview = plan.new_members[0]
        .preview
        .as_ref()
        .map_err(ToString::to_string)?;
    assert_eq!(preview.name, "tags");
    assert!(!preview.name_taken);

    assert_eq!(
        plan_for_pin(&fixture, &source_id, &first)?,
        [] as [engine::upstream::UpstreamMemberPreview; 0],
        "the same snapshot as the pin adds nothing"
    );
    Ok(())
}

fn plan_for_pin(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    snapshot: &UpstreamSnapshot,
) -> Result<Vec<engine::upstream::UpstreamMemberPreview>, Box<dyn Error>> {
    Ok(plan(fixture, source_id, snapshot)?.new_members)
}

#[test]
fn the_library_skills_list_every_skill_by_name() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (_, resource_ids) = install(&fixture, &two_members('a', "#!/bin/sh\n")?, &[])?;
    let UpstreamAnswer::LibrarySkills(skills) = read(&fixture, UpstreamQuery::LibrarySkills)?
    else {
        return Err("not the Library's skills".into());
    };
    assert_eq!(
        skills
            .iter()
            .map(|skill| (skill.name.as_str(), skill.slug.as_str()))
            .collect::<Vec<_>>(),
        [
            ("code-review", "code-review"),
            ("Own skill", "own-skill"),
            ("release-notes", "release-notes"),
        ]
    );
    for resource_id in &resource_ids {
        assert!(skills.iter().any(|skill| skill.resource_id == *resource_id));
    }
    Ok(())
}
