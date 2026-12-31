//! Who may submit each command that is the user's own decision.

use super::{ExecutionError, LibraryCommand, MUTATION_REFUSED, check_actor};
use crate::{
    ids::Generation,
    install_preview::ReviewedInstall,
    marketplace_follow::MarketplaceFollowWrite,
    mutations::{KeptResource, LibraryMutation},
    operation::{Actor, OperationContext},
    publication::{Publication, PublicationLayout},
    test_support::{test_id, test_operation},
    upstream::{FollowUpdates, InstallOrigin, ReviewedUpstream, UpdateCheckWrite},
};
use domain::{
    identifiers::{ResourceId, UpstreamSourceId},
    trust::{ApprovalKind, FileApproval},
    upstream::{CommitId, ProposedSource, UpstreamSnapshot},
};
use std::{collections::BTreeSet, error::Error, path::PathBuf};

const GENERATION: Generation = Generation(0);

fn resource() -> ResourceId {
    test_id("release-notes")
}

fn source() -> UpstreamSourceId {
    test_id("source-1")
}

/// The refusal `command` gets from `actor`, or `None` when it goes on to the backend.
fn refusal(command: &LibraryCommand, actor: Actor) -> Option<String> {
    let operation = OperationContext {
        actor,
        ..test_operation()
    };
    match check_actor::<std::io::Error>(command, &operation) {
        Ok(()) => None,
        Err(ExecutionError::Invalid(message)) => Some(message),
        Err(ExecutionError::Backend(_) | ExecutionError::Unexpected) => {
            panic!("the gate only refuses as invalid")
        }
    }
}

/// Every other caller gets `refused`; the app never does.
fn assert_gate(command: &LibraryCommand, refused: Option<&str>) -> Result<(), Box<dyn Error>> {
    for actor in [Actor::agent("claude-code")?, Actor::cli("terminal")?] {
        assert_eq!(
            refusal(command, actor.clone()).as_deref(),
            refused,
            "{actor:?}: {command:?}"
        );
    }
    assert_eq!(refusal(command, Actor::app()), None, "{command:?}");
    Ok(())
}

fn allowing_no_files_so_granting_no_trust() -> Box<ReviewedInstall> {
    allowing(Vec::new())
}

fn allowing(allowed: Vec<FileApproval>) -> Box<ReviewedInstall> {
    Box::new(ReviewedInstall {
        bundle_digest: None,
        allowed,
        declined: Vec::new(),
        excluded_target_ids: Vec::new(),
        request_id: None,
        project_id: None,
    })
}

fn upstream_grants() -> Result<[LibraryMutation; 3], Box<dyn Error>> {
    let kind = ProposedSource::parse("https://github.com/acme/skills", None, None)?.kind();
    let snapshot = UpstreamSnapshot::new(CommitId::parse(&"a".repeat(40))?, Vec::new())?;
    let reviewed = Box::new(ReviewedUpstream {
        kind: kind.clone(),
        base_pin: None,
        commit: snapshot.commit.clone(),
        upstream_digest: snapshot.upstream_digest.clone(),
        members: Vec::new(),
        request_id: None,
        project_id: None,
        origin: InstallOrigin::default(),
    });
    let snapshot = Box::new(snapshot);
    Ok([
        LibraryMutation::InstallFromUpstream {
            kind,
            snapshot: snapshot.clone(),
            reviewed: reviewed.clone(),
        },
        LibraryMutation::ResolveUpstream {
            source_id: source(),
            snapshot: snapshot.clone(),
            members: Vec::new(),
            reviewed: reviewed.clone(),
        },
        LibraryMutation::AddUpstreamMembers {
            source_id: source(),
            snapshot,
            reviewed,
        },
    ])
}

#[test]
fn only_the_app_grants_trust() -> Result<(), Box<dyn Error>> {
    let approval = FileApproval {
        path: "SKILL.md".to_owned(),
        digest: "digest".to_owned(),
        kind: ApprovalKind::Permissions,
    };
    let mut grants = vec![
        LibraryMutation::TrustProject {
            project_id: "project".to_owned(),
            resources: Vec::new(),
            scripts: Vec::new(),
        },
        LibraryMutation::ApproveFiles {
            resource_id: resource(),
            approvals: Vec::new(),
            request_id: None,
        },
        LibraryMutation::AllowRequestedPermissions {
            request_id: "request".to_owned(),
        },
        LibraryMutation::ImportFolder {
            path: "/skill".to_owned(),
            project_id: None,
            reviewed: allowing(vec![approval.clone()]),
        },
        LibraryMutation::ReplaceWithFolder {
            path: "/skill".to_owned(),
            resource_id: resource(),
            reviewed: allowing(vec![approval]),
        },
    ];
    grants.extend(upstream_grants()?);
    for mutation in grants {
        assert!(mutation.is_trust_grant(), "{mutation:?}");
        let command = LibraryCommand::Mutate {
            generation: GENERATION,
            mutation,
        };
        assert_gate(&command, Some(MUTATION_REFUSED))?;
    }
    Ok(())
}

#[test]
fn only_the_app_makes_the_users_other_decisions() -> Result<(), Box<dyn Error>> {
    let resource_id = resource();
    let target_id = "target".to_owned();
    for mutation in [
        LibraryMutation::StopUpstreamUpdates {
            resource_id: resource(),
        },
        LibraryMutation::SetUpstreamUpdates {
            resource_id: resource(),
            updates: FollowUpdates::Paused,
        },
        LibraryMutation::UseSourceVersion {
            resource_id: resource(),
        },
        LibraryMutation::RemoveUpstreamSource {
            source_id: source(),
        },
        LibraryMutation::RemoveProject {
            project_id: "project".to_owned(),
        },
        LibraryMutation::ExcludeTarget {
            resource_id: resource(),
            target_id: target_id.clone(),
        },
        LibraryMutation::ReplaceInstructionFile {
            resource_id: resource(),
            target_id: target_id.clone(),
        },
        LibraryMutation::SyncCopies {
            resource_id: resource(),
            target_ids: vec![target_id.clone()],
        },
        LibraryMutation::UseHarnessCopy {
            resource_id: resource(),
            target_id,
            digest: "digest".to_owned(),
            expected_head_revision_id: test_id("revision"),
        },
        LibraryMutation::DeclineFiles {
            resource_id: resource(),
            declines: Vec::new(),
        },
        LibraryMutation::KeepResources {
            resources: vec![KeptResource {
                resource_id: resource(),
                bundle_digest: test_id("digest"),
            }],
        },
        LibraryMutation::UnkeepResources {
            resource_ids: vec![resource()],
        },
        LibraryMutation::ReplaceWithFolder {
            path: "/skill".to_owned(),
            resource_id,
            reviewed: allowing(Vec::new()),
        },
        LibraryMutation::DeleteResources { plans: Vec::new() },
    ] {
        assert!(!mutation.is_trust_grant(), "{mutation:?}");
        let command = LibraryCommand::Mutate {
            generation: GENERATION,
            mutation,
        };
        assert_gate(&command, Some(MUTATION_REFUSED))?;
    }
    Ok(())
}

#[test]
fn any_writer_submits_what_is_not_the_users_own_decision() -> Result<(), Box<dyn Error>> {
    for mutation in [
        // Turn on undoes it.
        LibraryMutation::TurnOff {
            resource_ids: vec![resource()],
        },
        LibraryMutation::TurnOn {
            resource_ids: vec![resource()],
        },
        LibraryMutation::ClearActivityHistory { effective_at_ms: 0 },
        LibraryMutation::ImportFolder {
            path: "/skill".to_owned(),
            project_id: None,
            reviewed: allowing_no_files_so_granting_no_trust(),
        },
    ] {
        let command = LibraryCommand::Mutate {
            generation: GENERATION,
            mutation,
        };
        assert_gate(&command, None)?;
    }
    Ok(())
}

#[test]
fn recorded_decisions_are_the_apps_and_recorded_facts_are_anyones() -> Result<(), Box<dyn Error>> {
    const PREFERENCES: Option<&str> = Some("only the app may change source update preferences");
    const FOLLOWS: Option<&str> = Some("only the app may change followed marketplaces");
    for (write, refused) in [
        (UpdateCheckWrite::Paused { paused: true }, PREFERENCES),
        (UpdateCheckWrite::Paused { paused: false }, PREFERENCES),
        (
            UpdateCheckWrite::SkipNewMembers { paths: Vec::new() },
            PREFERENCES,
        ),
        (UpdateCheckWrite::Notified { at_ms: 1 }, None),
        (UpdateCheckWrite::FoldersAtPin { paths: Vec::new() }, None),
    ] {
        let command = LibraryCommand::RecordUpdateCheck {
            generation: GENERATION,
            source_id: source(),
            write,
        };
        assert_gate(&command, refused)?;
    }

    let catalog = ProposedSource::parse("https://github.com/acme/plugins", None, None)?;
    for (write, refused) in [
        (
            MarketplaceFollowWrite::Follow {
                catalog: catalog.clone(),
                at_ms: 1,
                read: None,
            },
            FOLLOWS,
        ),
        (
            MarketplaceFollowWrite::Unfollow {
                catalog: catalog.clone(),
            },
            FOLLOWS,
        ),
        (
            MarketplaceFollowWrite::Seen {
                catalog: catalog.clone(),
                plugins: BTreeSet::new(),
            },
            FOLLOWS,
        ),
        (
            MarketplaceFollowWrite::Checked {
                catalog: catalog.clone(),
                at_ms: 1,
                commit: CommitId::parse(&"a".repeat(40))?,
                plugins: BTreeSet::new(),
            },
            None,
        ),
        (MarketplaceFollowWrite::Notified { catalog, at_ms: 1 }, None),
    ] {
        let command = LibraryCommand::RecordMarketplaceFollow {
            generation: GENERATION,
            write,
        };
        assert_gate(&command, refused)?;
    }
    Ok(())
}

#[test]
fn only_the_app_resolves_copies_and_publications() -> Result<(), Box<dyn Error>> {
    let clone_path = PathBuf::from("/team-plugins");
    let publication = Box::new(Publication {
        resource_id: resource(),
        clone_path: clone_path.clone(),
        remote_identity: None,
        skill_path: "skills/release-notes".to_owned(),
        layout: PublicationLayout::Bundle,
        created_by_kitling: true,
        revision_id: test_id("revision"),
        files_digest: test_id("digest"),
        published_at_ms: 1,
    });
    for (command, refused) in [
        (
            LibraryCommand::ResolveNumberedCopies {
                generation: GENERATION,
                remove: true,
            },
            "only the app may resolve numbered copies",
        ),
        (
            LibraryCommand::DismissPluginDuplicateCleanup {
                generation: GENERATION,
            },
            "only the app may dismiss the plugin duplicate cleanup",
        ),
        (
            LibraryCommand::UndoSetup {
                generation: GENERATION,
            },
            "only the app may undo Setup",
        ),
        (
            LibraryCommand::RecordSetupChoices {
                generation: GENERATION,
                choices: Vec::new(),
            },
            "only the app may answer for Setup",
        ),
        (
            LibraryCommand::RecordPublication {
                generation: GENERATION,
                publication,
            },
            "only the app may record a publication",
        ),
        (
            LibraryCommand::ForgetPublication {
                generation: GENERATION,
                resource_id: resource(),
                clone_path,
            },
            "only the app may forget a publication",
        ),
    ] {
        assert_gate(&command, Some(refused))?;
    }
    Ok(())
}
