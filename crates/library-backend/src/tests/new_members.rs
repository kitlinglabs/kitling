//! New members of a followed source, and the author's own skills in a marketplace they follow.

use super::upstream::{Fixture, committed, defaults, delete, fixture, own_skill_id, snapshot};
use super::*;
use domain::identifiers::{BundleDigest, RevisionId, UpstreamSourceId};
use domain::upstream::{
    ProposedSource, SourceUrl, UpstreamPath, UpstreamSnapshot, UpstreamSourceKind,
};
use engine::install_preview::{InstallDecision, ReviewedInstall};
use engine::operation::Actor;
use engine::publication::{Publication, PublicationLayout};
use engine::upstream::{
    FoundUpdate, MemberChoice, ReviewedMember, ReviewedUpstream, UpdateCheckWrite, UpstreamAnswer,
    UpstreamQuery, UpstreamSourceStatus, UpstreamUpdatePlan, added_member_reviews,
};
use std::error::Error;

fn skill(name: &str) -> String {
    format!("---\nname: {name}\ndescription: The {name} skill.\n---\n# {name}\n")
}

fn git_kind() -> Result<UpstreamSourceKind, Box<dyn Error>> {
    Ok(UpstreamSourceKind::Git {
        url: SourceUrl::parse("https://github.com/acme/skills")?,
        path: None,
        reference: None,
    })
}

fn skills(commit: char, names: &[&str]) -> Result<UpstreamSnapshot, Box<dyn Error>> {
    let files = names
        .iter()
        .map(|name| (format!("{name}/SKILL.md"), skill(name)))
        .collect::<Vec<_>>();
    snapshot(
        commit,
        &files
            .iter()
            .map(|(path, content)| (path.as_str(), content.as_str(), false))
            .collect::<Vec<_>>(),
    )
}

fn path(value: &str) -> Result<Option<UpstreamPath>, Box<dyn Error>> {
    Ok(Some(UpstreamPath::parse(value)?))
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
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Result<engine::upstream::UpstreamInstallPreview, Box<dyn Error>> {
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

fn install(
    fixture: &Fixture,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    skip: &[&str],
) -> Result<(UpstreamSourceId, Vec<ResourceId>), Box<dyn Error>> {
    let members = preview(fixture, kind, snapshot)?
        .members
        .into_iter()
        .map(|member| {
            let preview = member.preview.map_err(|refusal| refusal.to_string())?;
            let skipped = member
                .upstream_path
                .as_ref()
                .is_some_and(|path| skip.contains(&path.as_str()));
            Ok(ReviewedMember {
                upstream_path: member.upstream_path,
                review: ReviewedInstall {
                    bundle_digest: Some(preview.bundle_digest.clone()),
                    declined: preview
                        .decisions
                        .iter()
                        .flat_map(InstallDecision::approvals)
                        .collect(),
                    ..ReviewedInstall::default()
                },
                choice: if skipped {
                    MemberChoice::Skip
                } else {
                    MemberChoice::Install
                },
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    committed(
        fixture
            .coordinator
            .mutate(LibraryMutation::InstallFromUpstream {
                kind: kind.clone(),
                snapshot: Box::new(snapshot.clone()),
                reviewed: Box::new(ReviewedUpstream {
                    kind: kind.clone(),
                    base_pin: None,
                    commit: snapshot.commit.clone(),
                    upstream_digest: snapshot.upstream_digest.clone(),
                    members,
                    request_id: None,
                    project_id: None,
                    origin: engine::upstream::InstallOrigin::Reviewed,
                }),
            })?,
    )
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

fn plan(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    snapshot: &UpstreamSnapshot,
) -> Result<UpstreamUpdatePlan, Box<dyn Error>> {
    match read(
        fixture,
        UpstreamQuery::PlanUpdate {
            source_id: source_id.clone(),
            kind: status(fixture, source_id)?.source.kind,
            snapshot: Box::new(snapshot.clone()),
        },
    )? {
        UpstreamAnswer::PlanUpdate(plan) => Ok(plan),
        _ => Err("not a plan".into()),
    }
}

fn new_paths(plan: &UpstreamUpdatePlan) -> Vec<Option<UpstreamPath>> {
    plan.new_members
        .iter()
        .map(|member| member.upstream_path.clone())
        .collect()
}

fn record_check(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    write: UpdateCheckWrite,
    actor: Actor,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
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
}

fn resolve(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    incoming: &UpstreamSnapshot,
) -> Result<(), Box<dyn Error>> {
    let plan = plan(fixture, source_id, incoming)?;
    fixture
        .coordinator
        .mutate(LibraryMutation::ResolveUpstream {
            source_id: source_id.clone(),
            snapshot: Box::new(incoming.clone()),
            members: defaults(&plan),
            reviewed: Box::new(ReviewedUpstream {
                kind: plan_kind(fixture, source_id)?,
                base_pin: Some(plan.pin.clone()),
                commit: incoming.commit.clone(),
                upstream_digest: incoming.upstream_digest.clone(),
                members: engine::upstream::declined_reviews(&plan)
                    .map_err(|refusal| refusal.to_string())?,
                request_id: None,
                project_id: None,
                origin: engine::upstream::InstallOrigin::Reviewed,
            }),
        })?;
    Ok(())
}

fn plan_kind(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
) -> Result<UpstreamSourceKind, Box<dyn Error>> {
    Ok(status(fixture, source_id)?.source.kind)
}

fn add(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    at: &UpstreamSnapshot,
    paths: &[Option<UpstreamPath>],
) -> Result<LibraryMutation, Box<dyn Error>> {
    let plan = plan(fixture, source_id, at)?;
    Ok(LibraryMutation::AddUpstreamMembers {
        source_id: source_id.clone(),
        snapshot: Box::new(at.clone()),
        reviewed: Box::new(ReviewedUpstream {
            kind: plan_kind(fixture, source_id)?,
            base_pin: Some(plan.pin.clone()),
            commit: at.commit.clone(),
            upstream_digest: at.upstream_digest.clone(),
            members: added_member_reviews(&plan, paths).map_err(|refusal| refusal.to_string())?,
            request_id: None,
            project_id: None,
            origin: engine::upstream::InstallOrigin::Reviewed,
        }),
    })
}

fn submit(
    fixture: &Fixture,
    mutation: LibraryMutation,
    actor: Actor,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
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
}

fn refusal(result: Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>>) -> String {
    match result {
        Ok(result) => format!("not refused: {result:?}"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn only_a_folder_never_answered_is_new() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let kind = git_kind()?;
    let (source_id, ids) = install(
        &fixture,
        &kind,
        &skills('a', &["deploy", "lint", "review", "triage"])?,
        &["triage"],
    )?;
    assert_eq!(ids.len(), 3, "triage was skipped at install");
    let incoming = skills('b', &["added", "deploy", "lint", "review", "triage"])?;
    assert_eq!(
        new_paths(&plan(&fixture, &source_id, &incoming)?),
        vec![path("added")?]
    );

    delete(&fixture, &ids[0])?;
    fixture
        .coordinator
        .mutate(LibraryMutation::StopUpstreamUpdates {
            resource_id: ids[1].clone(),
        })?;
    assert_eq!(
        status(&fixture, &source_id)?.members.len(),
        1,
        "review still follows"
    );
    assert_eq!(
        new_paths(&plan(&fixture, &source_id, &incoming)?),
        vec![path("added")?],
        "a deleted, an unfollowed and a skipped member are not new"
    );
    Ok(())
}

#[test]
fn new_members_alone_offer_an_update_until_skipped() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &git_kind()?, &skills('a', &["deploy"])?, &[])?;
    let source = status(&fixture, &source_id)?.source;
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::Checked {
            checked_at_ms: 10,
            base_pin: source.pin.clone(),
            kind: source.kind.clone(),
            outcome: Ok(Some(FoundUpdate {
                pin: source.pin.clone(),
                changed_members: Vec::new(),
                new_members: vec![path("added")?, path("deploy")?, path("other")?],
            })),
        },
        Actor::app(),
    )?;
    let offered = status(&fixture, &source_id)?;
    assert_eq!(offered.offered_update(), Some(&source.pin));
    assert_eq!(
        offered.offered_changes(),
        None,
        "nothing to apply for the user"
    );
    assert_eq!(
        offered.new_members(),
        [path("added")?, path("other")?],
        "a member is never new"
    );

    let skip = UpdateCheckWrite::SkipNewMembers {
        paths: vec![path("added")?],
    };
    record_check(&fixture, &source_id, skip, Actor::app())?;
    assert_eq!(
        status(&fixture, &source_id)?.new_members(),
        [path("other")?]
    );
    record_check(
        &fixture,
        &source_id,
        UpdateCheckWrite::SkipNewMembers {
            paths: vec![path("other")?],
        },
        Actor::app(),
    )?;
    let skipped = status(&fixture, &source_id)?;
    assert_eq!(
        (skipped.offered_update(), skipped.new_members()),
        (None, &[][..])
    );
    let incoming = skills('b', &["added", "deploy", "other"])?;
    assert!(
        plan(&fixture, &source_id, &incoming)?
            .new_members
            .is_empty(),
        "a skipped member is never offered again"
    );
    Ok(())
}

#[test]
fn add_installs_a_new_member_into_the_source() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &git_kind()?, &skills('a', &["deploy"])?, &[])?;
    let incoming = skills('b', &["added", "deploy"])?;
    let early = add(&fixture, &source_id, &incoming, &[path("added")?])?;
    assert!(
        refusal(submit(&fixture, early, Actor::app())).contains("Source changed"),
        "a member is added at the source's pin, after the update resolves"
    );
    resolve(&fixture, &source_id, &incoming)?;
    let added = add(&fixture, &source_id, &incoming, &[path("added")?])?;
    let (added_to, ids) = committed(submit(&fixture, added.clone(), Actor::app())?)?;
    assert_eq!((added_to, ids.len()), (source_id.clone(), 1));
    let mut members = status(&fixture, &source_id)?
        .members
        .into_iter()
        .map(|member| (member.name, member.upstream_path))
        .collect::<Vec<_>>();
    members.sort();
    assert_eq!(
        members,
        vec![
            ("added".to_owned(), path("added")?),
            ("deploy".to_owned(), path("deploy")?)
        ]
    );
    assert_eq!(
        plan(&fixture, &source_id, &incoming)?.new_members,
        [] as [engine::upstream::UpstreamMemberPreview; 0]
    );
    assert!(
        refusal(submit(&fixture, added, Actor::app())).contains("Source changed"),
        "a member is never added twice"
    );
    Ok(())
}

fn record_publication(fixture: &Fixture, publication: Publication) -> Result<(), Box<dyn Error>> {
    let result = fixture
        .coordinator
        .execute(LibraryCommand::RecordPublication {
            generation: fixture.coordinator.current_generation()?,
            publication: Box::new(publication),
        })?;
    if !matches!(result, CommandResult::PublicationRecorded {}) {
        return Err(format!("not recorded: {result:?}").into());
    }
    Ok(())
}

fn publications(fixture: &Fixture) -> Result<Vec<Publication>, Box<dyn Error>> {
    match read(fixture, UpstreamQuery::Publications)? {
        UpstreamAnswer::Publications(publications) => Ok(publications),
        _ => Err("not publications".into()),
    }
}

fn bundle_kind() -> Result<UpstreamSourceKind, Box<dyn Error>> {
    let repository = || ProposedSource::parse("https://github.com/acme/team-plugins", None, None);
    Ok(UpstreamSourceKind::Marketplace {
        catalog: repository()?,
        plugin: domain::upstream::UpstreamName::parse("team-plugins")?,
        location: repository()?,
        definition: None,
    })
}

fn bundle(commit: char, own: &str) -> Result<UpstreamSnapshot, Box<dyn Error>> {
    snapshot(
        commit,
        &[
            (
                ".claude-plugin/plugin.json",
                r#"{"name": "team-plugins", "version": "1.0.0"}"#,
                false,
            ),
            ("skills/own-skill/SKILL.md", own, false),
            ("skills/team-skill/SKILL.md", &skill("team-skill"), false),
        ],
    )
}

#[test]
fn following_your_own_marketplace_installs_only_the_others() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let own = own_skill_id(&fixture)?;
    let publication = Publication {
        resource_id: own.clone(),
        clone_path: fixture.home.path().join("team-plugins"),
        remote_identity: Some("github.com/acme/team-plugins".into()),
        skill_path: "skills/own-skill".into(),
        layout: PublicationLayout::Bundle,
        created_by_kitling: true,
        revision_id: RevisionId::try_new("revision-published")?,
        files_digest: BundleDigest::try_new(format!("sha256:{}", "a".repeat(64)))?,
        published_at_ms: 1,
    };
    record_publication(&fixture, publication.clone())?;
    assert_eq!(publications(&fixture)?, vec![publication]);

    let kind = bundle_kind()?;
    let published = bundle('a', &skill("own-skill"))?;
    let read = preview(&fixture, &kind, &published)?;
    assert_eq!(
        read.yours,
        vec![engine::upstream::YourMember {
            upstream_path: path("skills/own-skill")?,
            resource_id: own.clone(),
        }]
    );
    assert_eq!(
        read.members
            .iter()
            .map(|member| member.upstream_path.clone())
            .collect::<Vec<_>>(),
        vec![path("skills/team-skill")?],
        "the author's own skill is never offered for install"
    );
    let resources_before = load_test_snapshot(fixture.library.path())?.resources.len();
    let (source_id, installed) = install(&fixture, &kind, &published, &[])?;
    assert_eq!(installed.len(), 1);
    assert_eq!(
        load_test_snapshot(fixture.library.path())?.resources.len(),
        resources_before + 1,
        "no second copy of the author's skill"
    );
    assert!(
        status(&fixture, &source_id)?
            .members
            .iter()
            .all(|member| member.resource_id != own),
        "the author's Resource follows no source"
    );

    let changed = bundle('b', &skill("own-skill").replace("# own-skill", "# Changed"))?;
    let update = plan(&fixture, &source_id, &changed)?;
    assert!(update.new_members.is_empty(), "never offered as new");
    assert!(
        !update
            .members
            .iter()
            .any(engine::upstream::UpstreamMemberUpdate::changes),
        "no member changes, so no update is offered"
    );
    Ok(())
}

#[test]
fn deleting_a_skill_deletes_its_publications_and_leaves_the_clone() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let own = own_skill_id(&fixture)?;
    let clone = fixture.home.path().join("team-plugins");
    fs::create_dir_all(clone.join("skills/own-skill"))?;
    fs::write(clone.join("skills/own-skill/SKILL.md"), "# Own skill\n")?;
    record_publication(
        &fixture,
        Publication {
            resource_id: own.clone(),
            clone_path: clone.clone(),
            remote_identity: None,
            skill_path: "skills/own-skill".into(),
            layout: PublicationLayout::Bundle,
            created_by_kitling: false,
            revision_id: RevisionId::try_new("revision-published")?,
            files_digest: BundleDigest::try_new(format!("sha256:{}", "a".repeat(64)))?,
            published_at_ms: 1,
        },
    )?;
    delete(&fixture, &own)?;
    assert_eq!(
        publications(&fixture)?,
        [] as [engine::publication::Publication; 0]
    );
    assert_eq!(
        fs::read_to_string(clone.join("skills/own-skill/SKILL.md"))?,
        "# Own skill\n"
    );
    Ok(())
}

#[test]
fn a_source_never_holds_more_members_than_the_cap() -> Result<(), Box<dyn Error>> {
    use domain::upstream::MAX_UPSTREAM_MEMBERS;
    let over_cap = format!("A source may hold at most {MAX_UPSTREAM_MEMBERS} Resources");
    let fixture = fixture()?;
    let kind = git_kind()?;
    let names = (0..=MAX_UPSTREAM_MEMBERS)
        .map(|index| format!("skill-{index}"))
        .collect::<Vec<_>>();
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    let refused = preview(&fixture, &kind, &skills('a', &names)?)
        .err()
        .map(|error| error.to_string());
    assert!(
        refused
            .as_ref()
            .is_some_and(|refused| refused.contains(&over_cap)),
        "{refused:?}"
    );

    let first = skills('a', &["deploy"])?;
    let (source_id, _) = install(&fixture, &kind, &first, &[])?;
    let adding = |count: usize| -> Result<String, Box<dyn Error>> {
        let mut adding = add(&fixture, &source_id, &first, &[])?;
        if let LibraryMutation::AddUpstreamMembers { reviewed, .. } = &mut adding {
            reviewed.members = names[..count]
                .iter()
                .map(|name| {
                    Ok(ReviewedMember {
                        upstream_path: path(name)?,
                        review: ReviewedInstall::default(),
                        choice: MemberChoice::Install,
                    })
                })
                .collect::<Result<_, Box<dyn Error>>>()?;
        }
        Ok(refusal(submit(&fixture, adding, Actor::app())))
    };
    let already_held = 1;
    let at_cap = adding(MAX_UPSTREAM_MEMBERS - already_held)?;
    assert!(
        !at_cap.contains(&over_cap),
        "up to the cap, what refuses these is that the source lacks them: {at_cap}"
    );
    let past_cap = adding(MAX_UPSTREAM_MEMBERS - already_held + 1)?;
    assert!(past_cap.contains(&over_cap), "{past_cap}");
    assert_eq!(status(&fixture, &source_id)?.members.len(), 1);
    Ok(())
}

#[test]
fn a_source_names_the_skills_it_did_not_bring_but_goes_by() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &git_kind()?, &skills('a', &["deploy"])?, &[])?;
    let mut own = Vec::new();
    for name in ["added", "unrelated"] {
        let created = fixture
            .coordinator
            .mutate(LibraryMutation::CreateResource {
                input: domain::inputs::CreateResourceInput {
                    name: name.into(),
                    description: "Mine.".into(),
                    kind: ResourceKind::Skill,
                    content: "Mine.\n".into(),
                    tags: Vec::new(),
                    invocation_policy: domain::resource::InvocationPolicy::default(),
                },
                project_id: None,
                idempotency_key: None,
            })?;
        let CommandResult::Mutation {
            outcome: MutationOutcome::Resource { resource_id },
            ..
        } = created
        else {
            return Err("create returned another result".into());
        };
        own.push(resource_id);
    }
    assert!(status(&fixture, &source_id)?.same_named.is_empty());

    let source = status(&fixture, &source_id)?.source;
    let found = UpdateCheckWrite::Checked {
        checked_at_ms: 10,
        base_pin: source.pin.clone(),
        kind: source.kind.clone(),
        outcome: Ok(Some(FoundUpdate {
            pin: source.pin,
            changed_members: Vec::new(),
            new_members: vec![path("skills/added")?],
        })),
    };
    record_check(&fixture, &source_id, found, Actor::app())?;
    let same_named = |fixture: &Fixture| -> Result<Vec<ResourceId>, Box<dyn Error>> {
        Ok(status(fixture, &source_id)?
            .same_named
            .into_iter()
            .map(|skill| skill.resource_id)
            .collect())
    };
    assert_eq!(same_named(&fixture)?, own[..1]);
    // Still so once the new member was turned down.
    let skip = UpdateCheckWrite::SkipNewMembers {
        paths: vec![path("skills/added")?],
    };
    record_check(&fixture, &source_id, skip, Actor::app())?;
    assert_eq!(same_named(&fixture)?, own[..1]);
    Ok(())
}
