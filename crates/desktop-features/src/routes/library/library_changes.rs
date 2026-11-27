//! Changes that happen to the Library without a click in this window: an agent's change, which
//! applies at once, and the updates a source applies on its own (Update automatically). Each is
//! told once as a notification: one change offers Undo (put back the version it had just before)
//! and What changed (its Version history); several close together are told as one count whose
//! What changed opens the first. The window decides when to show them (never over Setup).

use crate::routes::library::request_presenters::requester;
use crate::routes::library::source_presenters::list_name;
use desktop_app::supervisor::{ApplicationSupervisor, sources::AppliedUpdate};
use domain::identifiers::{ResourceId, RevisionId};
use domain::trust::visible_text;
use engine::ids::LibraryId;
use gpui::{Context, EventEmitter, Task};
use runtime::outcomes::AgentChange;
use std::time::Duration;

/// How long agent changes are gathered before they are told, so a burst reads as one
/// notification rather than a stack of them.
pub(crate) const AGENT_CHANGE_WINDOW: Duration = Duration::from_millis(1500);

/// What one notification about changes says and offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ChangeNotice {
    /// "Claude changed backend", "agents-sdk updated from cloudflare", "Claude changed 3 skills".
    pub(crate) line: String,
    /// The skill What changed (or Show) opens: the one changed, or the first of several.
    pub(crate) resource_id: ResourceId,
    /// That skill's name, for the buttons' accessible names. Untrusted text.
    pub(crate) name: String,
    /// The version What changed opens on, the one before the change; `None` when there was
    /// none (an agent added the skill), so the button is Show and opens its details.
    pub(crate) before: Option<RevisionId>,
    /// What Undo puts back: only for one change to one skill.
    pub(crate) undo: Option<UndoChange>,
}

/// Undo of one change: `resource_id` goes back to `previous_revision_id`, as long as its head is
/// still `revision_id` (the version the change made).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UndoChange {
    pub(crate) previous_revision_id: RevisionId,
    pub(crate) revision_id: RevisionId,
}

/// An Undo that found the skill changed since the change it would undo: it leaves the newer
/// change alone, and the skill's Version history opens.
pub(crate) const CHANGED_SINCE: &str = "This skill changed since. Use Version history to go back.";

/// Raised once per notification to tell.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChangeArrived(pub(crate) ChangeNotice);

/// "3 skills" or "1 skill".
fn skills(count: usize) -> String {
    if count == 1 {
        "1 skill".to_owned()
    } else {
        format!("{count} skills")
    }
}

/// The notice for agent changes gathered together; `None` for none.
///
/// Several changes to one skill, each from the version the one before made ([`agent_notices`]
/// splits any others), read as one change from its first version before to its last version
/// after. A skill an agent added has nothing to go back to, so it offers Show, not Undo.
/// Changes to several skills read as a count, with no Undo.
pub(crate) fn agent_notice(changes: &[AgentChange]) -> Option<ChangeNotice> {
    let first = changes.first()?;
    let last = changes.last()?;
    let agents = changes
        .iter()
        .map(|change| change.agent.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let who = if agents.len() == 1 {
        requester(&first.agent)
    } else {
        "Agents".to_owned()
    };
    let one_skill = changes
        .iter()
        .all(|change| change.resource_id == first.resource_id);
    if !one_skill {
        let count = changes
            .iter()
            .map(|change| &change.resource_id)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        return Some(ChangeNotice {
            line: format!("{who} changed {}", skills(count)),
            resource_id: first.resource_id.clone(),
            name: first.name.clone(),
            before: first.previous_revision_id.clone(),
            undo: None,
        });
    }
    let name = visible_text(&last.name);
    let Some(previous) = &first.previous_revision_id else {
        return Some(ChangeNotice {
            line: format!("{who} added {name}"),
            resource_id: first.resource_id.clone(),
            name: last.name.clone(),
            before: None,
            undo: None,
        });
    };
    Some(ChangeNotice {
        line: format!("{who} changed {name}"),
        resource_id: first.resource_id.clone(),
        name: last.name.clone(),
        before: Some(previous.clone()),
        undo: Some(UndoChange {
            previous_revision_id: previous.clone(),
            revision_id: last.revision_id.clone(),
        }),
    })
}

/// The notices for agent changes gathered together: changes to several skills are one count;
/// changes to one skill are one notice for each run in which every change starts from the
/// version the one before made, so a change in between (the user's, or one nobody reported) is
/// never folded into an Undo.
pub(crate) fn agent_notices(changes: &[AgentChange]) -> Vec<ChangeNotice> {
    let Some(first) = changes.first() else {
        return Vec::new();
    };
    if changes
        .iter()
        .any(|change| change.resource_id != first.resource_id)
    {
        return agent_notice(changes).into_iter().collect();
    }
    changes
        .chunk_by(|before, after| after.previous_revision_id.as_ref() == Some(&before.revision_id))
        .filter_map(agent_notice)
        .collect()
}

/// The notice for skills one daily pass updated on their own; `None` for none. One reads
/// "agents-sdk updated from cloudflare" with Undo; several read "12 skills updated from 3
/// sources" (or "from cloudflare" when they share one), whose What changed opens the first.
pub(crate) fn update_notice(applied: &[AppliedUpdate]) -> Option<ChangeNotice> {
    let first = applied.first()?;
    let member = &first.member;
    if let [_] = applied {
        return Some(ChangeNotice {
            line: format!(
                "{} updated from {}",
                visible_text(&member.name),
                visible_text(&list_name(&first.source))
            ),
            resource_id: member.resource_id.clone(),
            name: member.name.clone(),
            before: Some(member.previous_revision_id.clone()),
            undo: Some(UndoChange {
                previous_revision_id: member.previous_revision_id.clone(),
                revision_id: member.revision_id.clone(),
            }),
        });
    }
    let sources = applied
        .iter()
        .map(|update| list_name(&update.source))
        .collect::<std::collections::BTreeSet<_>>();
    let from = if sources.len() == 1 {
        visible_text(&list_name(&first.source))
    } else {
        format!("{} sources", sources.len())
    };
    Some(ChangeNotice {
        line: format!("{} updated from {from}", skills(applied.len())),
        resource_id: member.resource_id.clone(),
        name: member.name.clone(),
        before: Some(member.previous_revision_id.clone()),
        undo: None,
    })
}

/// The changes one Library reports while a window has it open.
#[derive(Default)]
pub(crate) struct LibraryChanges {
    /// Agent changes waiting for [`AGENT_CHANGE_WINDOW`] to pass, oldest first.
    gathering: Vec<AgentChange>,
    gather_task: Option<Task<()>>,
    agent_task: Option<Task<()>>,
    update_task: Option<Task<()>>,
}

impl EventEmitter<ChangeArrived> for LibraryChanges {}

impl LibraryChanges {
    /// Listens to `library`'s agent changes and automatic updates; a previous Library's stop.
    pub(crate) fn watch(&mut self, library: &LibraryId, cx: &Context<Self>) {
        self.gathering.clear();
        self.gather_task = None;
        let supervisor = cx.global::<ApplicationSupervisor>().handle();
        self.agent_task = supervisor.watch_agent_changes(library).map(|changes| {
            cx.spawn(async move |this, cx| {
                while let Ok(change) = changes.recv().await {
                    if this
                        .update(cx, |this, cx| this.receive_agent_change(change, cx))
                        .is_err()
                    {
                        return;
                    }
                }
            })
        });
        self.update_task = supervisor.watch_applied_updates(library).map(|batches| {
            cx.spawn(async move |this, cx| {
                while let Ok(applied) = batches.recv().await {
                    if this
                        .update(cx, |_, cx| Self::receive_applied_updates(&applied, cx))
                        .is_err()
                    {
                        return;
                    }
                }
            })
        });
    }

    /// Gathers `change`; the first of a burst starts the wait after which they are told.
    pub(crate) fn receive_agent_change(&mut self, change: AgentChange, cx: &Context<Self>) {
        self.gathering.push(change);
        if self.gather_task.is_some() {
            return;
        }
        self.gather_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AGENT_CHANGE_WINDOW).await;
            let _ = this.update(cx, |this, cx| {
                this.gather_task = None;
                let gathered = std::mem::take(&mut this.gathering);
                for notice in agent_notices(&gathered) {
                    cx.emit(ChangeArrived(notice));
                }
            });
        }));
    }

    /// Tells the skills one daily pass updated on their own.
    pub(crate) fn receive_applied_updates(applied: &[AppliedUpdate], cx: &mut Context<Self>) {
        if let Some(notice) = update_notice(applied) {
            cx.emit(ChangeArrived(notice));
        }
    }
}

#[cfg(test)]
#[path = "library_changes_tests.rs"]
pub(crate) mod tests;
