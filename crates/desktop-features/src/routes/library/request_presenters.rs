//! Copy for what waits for the user's yes: the "Wants more tools" row marker, the banner in a
//! Resource's details, and the lines that name a proposed source or a command-line trust request
//! (in a notification and in Settings). Every name an agent or a source chose is shown through
//! the sanitiser.

use super::library_requests::{LibraryRequests, RequestKey};
use crate::routes::library::install_sheet_presenters::permission_sentence;
use domain::{
    content_proposal::{ContentProposal, ProposedChange},
    identifiers::ResourceId,
    trust::visible_text,
};
use engine::install_preview::WaitingResource;

/// The row marker of a Resource waiting for a yes on more tools.
pub(crate) const WANTS_MORE_TOOLS: &str = "Wants more tools";
/// Opens a request's own review: Add from Git for a source, the install review for a trust
/// request.
pub(crate) const REVIEW: &str = "Review";
/// Removes a proposed source without adding it.
pub(crate) const DISMISS: &str = "Dismiss";
/// An answer that changed nothing.
pub(crate) const ANSWER_FAILED: &str = "Couldn't save your answer. Nothing changed.";
/// The line under permissions left waiting.
pub(crate) const FILES_NOTE: &str = "Until you allow them, it's used without these.";

/// Who filed a request, in plain words: "Claude" for `agent:claude-code`, "Terminal" for
/// `cli:terminal`. Starts with a capital, as it opens every line it is in.
pub(crate) fn requester(actor: &str) -> String {
    let name = actor
        .strip_prefix("agent:")
        .or_else(|| actor.strip_prefix("cli:"))
        .unwrap_or(actor);
    let name = domain::revision::agent_display_name(name);
    let mut characters = name.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// "Claude wants to add acme/skills as a source".
pub(crate) fn source_request_line(request: &ContentProposal) -> String {
    format!(
        "{} wants to add {} as a source",
        requester(&request.actor),
        visible_text(&request.title)
    )
}

/// "Terminal asks to trust release-tools".
pub(crate) fn trust_request_line(request: &ContentProposal) -> String {
    format!(
        "{} asks to trust {}",
        requester(&request.actor),
        visible_text(&request.title)
    )
}

/// What a request not about a Resource says, wherever it shows; `None` for any other request.
pub(crate) fn request_line(request: &ContentProposal) -> Option<String> {
    match request.change {
        ProposedChange::Source(_) => Some(source_request_line(request)),
        ProposedChange::Trust(_) => Some(trust_request_line(request)),
        ProposedChange::Permissions(_) => None,
    }
}

/// Review's accessible name: "Review acme/skills".
pub(crate) fn review_label(request: &ContentProposal) -> String {
    format!("{REVIEW} {}", visible_text(&request.title))
}

/// The banner over a Resource's details while it waits for a yes on more tools.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RequestBanner {
    pub(crate) title: String,
    /// What it asks for: the tools, or one line per file.
    pub(crate) asks: Vec<String>,
    pub(crate) note: String,
    /// Allow and Don't allow wait while an answer is in flight.
    pub(crate) answering: bool,
    /// The last answer changed nothing.
    pub(crate) failed: bool,
}

/// What Allow and Don't allow on a Resource's banner answer: tools an agent's change asked for
/// first, then permissions left waiting on its files.
#[derive(Clone, Debug)]
pub(crate) enum PendingAnswer<'a> {
    /// A stored request: Allow takes the tools; Don't allow removes the request.
    Request(&'a ContentProposal),
    /// Permissions on files: Allow approves them; Don't allow declines them.
    Files(&'a WaitingResource),
}

impl PendingAnswer<'_> {
    /// The key its answer is tracked by.
    pub(crate) fn key(&self) -> RequestKey {
        match self {
            Self::Request(request) => RequestKey::Request(request.id.clone()),
            Self::Files(waiting) => RequestKey::Files(waiting.resource_id.clone()),
        }
    }
}

/// What `resource_id`'s banner answers, when it waits for a yes.
pub(crate) fn pending_answer<'a>(
    requests: &'a LibraryRequests,
    resource_id: &ResourceId,
) -> Option<PendingAnswer<'a>> {
    requests
        .permission_request(resource_id)
        .map(PendingAnswer::Request)
        .or_else(|| {
            requests
                .waiting_files(resource_id)
                .map(PendingAnswer::Files)
        })
}

/// "1 tool" and "2 tools".
fn tools(count: usize) -> String {
    if count == 1 {
        "1 tool".to_owned()
    } else {
        format!("{count} tools")
    }
}

/// The banner for `name` (`resource_id`), or `None` while nothing waits on it.
pub(crate) fn request_banner(
    requests: &LibraryRequests,
    resource_id: &ResourceId,
    name: &str,
) -> Option<RequestBanner> {
    let pending = pending_answer(requests, resource_id)?;
    let key = pending.key();
    let name = visible_text(name);
    let (title, asks, note) = match pending {
        PendingAnswer::Request(request) => {
            let ProposedChange::Permissions(permissions) = &request.change else {
                return None;
            };
            let agent = requester(&request.actor);
            let added = permissions
                .added
                .iter()
                .map(|tool| visible_text(tool))
                .collect::<Vec<_>>();
            (
                format!(
                    "{agent} wants {name} to run {} without asking",
                    tools(added.len())
                ),
                vec![added.join(", ")],
                // The request does not say whether the agent changed anything else, so the
                // note holds either way and names no kind.
                format!(
                    "Only these tools wait for you. Anything else {agent} changed is already applied, and Version history can undo it."
                ),
            )
        }
        PendingAnswer::Files(waiting) => (
            format!("{name} wants to do more without asking"),
            waiting_details(waiting),
            FILES_NOTE.to_owned(),
        ),
    };
    Some(RequestBanner {
        title,
        asks,
        note,
        answering: requests.is_answering(&key),
        failed: requests.answer_failed(&key),
    })
}

/// Each waiting file's question in full, one line each: "<path> · <what it does>".
pub(crate) fn waiting_details(resource: &WaitingResource) -> Vec<String> {
    resource
        .decisions
        .iter()
        .filter_map(|decision| {
            decision.permissions.as_ref().map(|ask| {
                format!(
                    "{} · {}",
                    visible_text(&decision.path),
                    permission_sentence(ask)
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::content_proposal::{ProposedPermissions, ProposedTrust};
    use engine::install_preview::{InstallDecision, Permission, PermissionsAsk};

    fn request(actor: &str, title: &str, change: ProposedChange) -> ContentProposal {
        ContentProposal {
            id: "request".into(),
            target_id: Some("release-notes".into()),
            base_etag: None,
            title: title.into(),
            actor: actor.into(),
            change,
            created_at: "2026-10-07T00:00:00Z".into(),
            updated_at: "2026-10-07T00:00:00Z".into(),
        }
    }

    /// A request names who filed it in plain words, never the raw actor id.
    #[test]
    fn requests_name_who_filed_them() {
        assert_eq!(requester("agent:claude-code"), "Claude");
        assert_eq!(requester("cli:terminal"), "Terminal");
        assert_eq!(requester("agent:mcp"), "An agent");
        let source = request(
            "agent:claude-code",
            "acme/skills",
            ProposedChange::Source(
                domain::upstream::ProposedSource::parse(
                    "https://github.com/acme/skills",
                    None,
                    None,
                )
                .unwrap_or_else(|error| panic!("source: {error}")),
            ),
        );
        assert_eq!(
            request_line(&source).as_deref(),
            Some("Claude wants to add acme/skills as a source")
        );
        assert_eq!(review_label(&source), "Review acme/skills");
        let trust = request(
            "cli:terminal",
            "release-tools",
            ProposedChange::Trust(ProposedTrust {
                request: "{}".into(),
            }),
        );
        assert_eq!(
            request_line(&trust).as_deref(),
            Some("Terminal asks to trust release-tools")
        );
    }

    /// Tools an agent asked for come first and name the agent; permissions left waiting on the
    /// files show when no agent request does.
    #[gpui::test]
    fn the_banner_shows_one_request_agent_first(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let requests = cx.new(|_| LibraryRequests::default());
        let resource_id: ResourceId = desktop_app::test_id("release-notes");
        requests.update(cx, |requests, cx| {
            requests.receive_test_waiting(
                engine::install_preview::WaitingApprovals {
                    resources: vec![WaitingResource {
                        resource_id: resource_id.clone(),
                        name: "release-notes".into(),
                        kind: domain::resource::ResourceKind::Skill,
                        decisions: vec![InstallDecision {
                            path: "SKILL.md".into(),
                            digest: "a".into(),
                            permissions: Some(PermissionsAsk::Fields(vec![Permission {
                                field: "model".into(),
                                value: "opus".into(),
                                entries: vec!["opus".into()],
                            }])),
                        }],
                    }],
                },
                cx,
            );
        });
        let files = requests.read_with(cx, |requests, _| {
            request_banner(requests, &resource_id, "release-notes")
        });
        assert_eq!(
            files.map(|banner| (banner.title, banner.asks)),
            Some((
                "release-notes wants to do more without asking".to_owned(),
                vec!["SKILL.md · Uses the opus model".to_owned()]
            ))
        );
        requests.update(cx, |requests, cx| {
            requests.receive_test_proposals(
                vec![request(
                    "agent:claude-code",
                    "release-notes",
                    ProposedChange::Permissions(ProposedPermissions {
                        requested: "---\nallowed-tools: Read\n---\n".into(),
                        added: vec!["Read".into()],
                    }),
                )],
                cx,
            );
        });
        let banner = requests
            .read_with(cx, |requests, _| {
                request_banner(requests, &resource_id, "release-notes")
            })
            .unwrap_or_else(|| panic!("a banner"));
        assert_eq!(
            banner.title,
            "Claude wants release-notes to run 1 tool without asking"
        );
        assert_eq!(banner.asks, ["Read"]);
    }
}
