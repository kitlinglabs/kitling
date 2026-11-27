//! The copy and the offers of change notifications.

use super::{UndoChange, agent_notice, agent_notices, update_notice};
use desktop_app::supervisor::sources::AppliedUpdate;
use domain::identifiers::{ResourceId, RevisionId};
use runtime::outcomes::AgentChange;

fn revision(n: u8) -> RevisionId {
    RevisionId::try_new(format!("rev-{n}")).unwrap_or_else(|error| panic!("revision id: {error:?}"))
}

fn resource(name: &str) -> ResourceId {
    ResourceId::try_new(format!("res-{name}"))
        .unwrap_or_else(|error| panic!("resource id: {error:?}"))
}

fn change(agent: &str, name: &str, previous: Option<u8>, after: u8) -> AgentChange {
    AgentChange {
        resource_id: resource(name),
        name: name.to_owned(),
        agent: agent.to_owned(),
        previous_revision_id: previous.map(revision),
        revision_id: revision(after),
        waiting_request_id: None,
    }
}

/// A Git source whose list name is `name` (`owner/repository`, or a bare name).
pub(crate) fn source_named(name: &str) -> domain::upstream::UpstreamSourceKind {
    let url = domain::upstream::SourceUrl::parse(&format!("https://github.com/{name}"))
        .unwrap_or_else(|error| panic!("source url {name}: {error}"));
    domain::upstream::UpstreamSourceKind::Git {
        url,
        path: None,
        reference: None,
    }
}

fn applied(source: &str, name: &str, previous: u8, after: u8) -> AppliedUpdate {
    AppliedUpdate {
        source: source_named(source),
        member: runtime::sources::UpdatedMember {
            resource_id: resource(name),
            name: name.to_owned(),
            previous_revision_id: revision(previous),
            revision_id: revision(after),
        },
    }
}

/// One agent change says who changed what, opens the version before, and Undo puts that one
/// back; several changes to the same skill read as one, from its first version to its last.
#[test]
fn one_agent_change_offers_undo_to_the_version_before() {
    let notice = agent_notice(&[change("claude-code", "backend", Some(1), 2)])
        .unwrap_or_else(|| panic!("a notice"));
    assert_eq!(notice.line, "Claude changed backend");
    assert_eq!(notice.before, Some(revision(1)));
    assert_eq!(
        notice.undo,
        Some(UndoChange {
            previous_revision_id: revision(1),
            revision_id: revision(2),
        })
    );

    let twice = agent_notice(&[
        change("claude-code", "backend", Some(1), 2),
        change("claude-code", "backend", Some(2), 3),
    ])
    .unwrap_or_else(|| panic!("a notice"));
    assert_eq!(twice.line, "Claude changed backend");
    assert_eq!(
        twice.undo,
        Some(UndoChange {
            previous_revision_id: revision(1),
            revision_id: revision(3),
        })
    );
}

/// A skill an agent added has nothing to go back to: it offers Show, never Undo (Undo would
/// have to delete it).
#[test]
fn an_added_skill_offers_no_undo() {
    let notice =
        agent_notice(&[change("codex", "notes", None, 1)]).unwrap_or_else(|| panic!("a notice"));
    assert_eq!(notice.line, "Codex added notes");
    assert_eq!(notice.before, None);
    assert_eq!(notice.undo, None);
}

/// Changes to several skills read as a count, with no Undo; What changed opens the first.
#[test]
fn several_agent_changes_read_as_a_count() {
    let notice = agent_notice(&[
        change("claude-code", "backend", Some(1), 2),
        change("claude-code", "notes", Some(3), 4),
        change("claude-code", "review", Some(5), 6),
    ])
    .unwrap_or_else(|| panic!("a notice"));
    assert_eq!(notice.line, "Claude changed 3 skills");
    assert_eq!(notice.resource_id, resource("backend"));
    assert_eq!(notice.before, Some(revision(1)));
    assert_eq!(notice.undo, None);

    let mixed = agent_notice(&[
        change("claude-code", "backend", Some(1), 2),
        change("codex", "notes", Some(3), 4),
    ])
    .unwrap_or_else(|| panic!("a notice"));
    assert_eq!(mixed.line, "Agents changed 2 skills");
    assert_eq!(agent_notice(&[]), None);
}

/// One skill updated on its own says from where and offers Undo to the version captured when
/// the update applied; several read as a count with What changed only.
#[test]
fn automatic_updates_say_what_updated_from_where() {
    let one = update_notice(&[applied("cloudflare", "agents-sdk", 1, 2)])
        .unwrap_or_else(|| panic!("a notice"));
    assert_eq!(one.line, "agents-sdk updated from cloudflare");
    assert_eq!(
        one.undo,
        Some(UndoChange {
            previous_revision_id: revision(1),
            revision_id: revision(2),
        })
    );

    let many = update_notice(&[
        applied("cloudflare", "agents-sdk", 1, 2),
        applied("acme/skills", "review", 3, 4),
        applied("grepika", "search", 5, 6),
    ])
    .unwrap_or_else(|| panic!("a notice"));
    assert_eq!(many.line, "3 skills updated from 3 sources");
    assert_eq!(many.undo, None);
    assert_eq!(many.resource_id, resource("agents-sdk"));

    let one_source = update_notice(&[
        applied("cloudflare", "agents-sdk", 1, 2),
        applied("cloudflare", "workers", 3, 4),
    ])
    .unwrap_or_else(|| panic!("a notice"));
    assert_eq!(one_source.line, "2 skills updated from cloudflare");
    assert_eq!(update_notice(&[]), None);
}

/// Changes to one skill are told as one only while each starts from the version the one before
/// made; a change in between (the user's, or another agent's) splits them, and each part's Undo
/// goes back only over its own changes.
#[test]
fn changes_to_one_skill_with_another_in_between_are_told_apart() {
    let chained = agent_notices(&[
        change("claude-code", "backend", Some(1), 2),
        change("claude-code", "backend", Some(2), 3),
    ]);
    assert_eq!(chained.len(), 1);

    let split = agent_notices(&[
        change("claude-code", "backend", Some(1), 2),
        change("claude-code", "backend", Some(5), 6),
    ]);
    assert_eq!(
        split
            .iter()
            .map(|notice| notice.undo.clone())
            .collect::<Vec<_>>(),
        vec![
            Some(UndoChange {
                previous_revision_id: revision(1),
                revision_id: revision(2),
            }),
            Some(UndoChange {
                previous_revision_id: revision(5),
                revision_id: revision(6),
            }),
        ]
    );
    assert!(agent_notices(&[]).is_empty());
    assert_eq!(
        agent_notices(&[
            change("claude-code", "backend", Some(1), 2),
            change("claude-code", "notes", Some(3), 4),
        ])
        .len(),
        1,
        "several skills are one count"
    );
}
