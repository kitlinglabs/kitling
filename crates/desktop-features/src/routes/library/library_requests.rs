//! What waits for the user's yes in one Library, kept current so each request can show where it
//! belongs. There is no page of them: a Resource's own requests (permissions left waiting, tools
//! an agent's change asked for) show on its row ("Wants more tools") and as a banner in its
//! details; a proposed source shows in Settings › Sources and a command-line trust request in
//! Settings › Agents. Those two are not about a Resource, so each also raises one notification
//! when it first arrives.

use desktop_app::supervisor::{
    ApplicationSupervisor, SupervisorRequestError, approval_links::ApprovalPlace,
    proposals::Proposals,
};
use domain::approval_link::ApprovalLink;
use domain::{
    content_proposal::{ContentProposal, ProposedChange},
    identifiers::ResourceId,
};
use engine::ids::LibraryId;
use engine::install_preview::{WaitingApprovals, WaitingResource};
use gpui::{App, Context, EventEmitter, Task};
use std::collections::HashSet;

/// How many times a failed request read is tried again before waiting for the next change.
const PROPOSAL_READ_RETRIES: u32 = 5;
/// The first retry's delay; each later one doubles it (100 ms to 1.6 s).
const PROPOSAL_READ_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// One answer in flight, or one that changed nothing: by Resource for permissions left waiting,
/// by request id for everything else.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum RequestKey {
    /// The permissions waiting on one Resource's files.
    Files(ResourceId),
    /// One stored request.
    Request(String),
}

/// Raised when a request that is not about a Resource (a proposed source, a command-line trust
/// request) is first seen, so the window can announce it once.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RequestArrived(pub(crate) ContentProposal);

/// Raised when an approval link the app was asked to open has been read against the Library:
/// where its decision is made, or that nothing waits.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ApprovalLinkResolved(pub(crate) ApprovalPlace);

/// Raised when an approval link names a permissions request this window saw, which has since
/// been answered: the Resource it was about.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ApprovalLinkDecided(pub(crate) ResourceId);

/// What waits for the user in one Library.
#[derive(Default)]
pub(crate) struct LibraryRequests {
    /// The Library watched, for reading what waits again.
    library: Option<LibraryId>,
    /// Resources whose files hold permissions neither allowed nor declined.
    waiting: Vec<WaitingResource>,
    /// Requests waiting for a yes: tools an agent asked for, proposed sources, and command-line
    /// trust requests. Prompt and Context proposals from before agents applied their changes are
    /// left out: nothing answers them any more.
    requests: Vec<ContentProposal>,
    /// The Resources that `waiting` or a permissions request in `requests` names, rebuilt with
    /// them, so each Library row's "Wants more tools" is one lookup.
    wanting_more_tools: HashSet<ResourceId>,
    answering: Vec<RequestKey>,
    failed: Vec<RequestKey>,
    /// Requests already announced in this window, so a re-read never announces one twice.
    announced: HashSet<String>,
    waiting_task: Option<Task<()>>,
    watch_task: Option<Task<()>>,
    /// An approval link to read once a Library is watched (a link can open the app before its
    /// Library is), and the read of the newest one.
    pending_link: Option<ApprovalLink>,
    link_task: Option<Task<()>>,
    /// The Resource each permissions request this window saw was about, kept once it is
    /// answered, so a link to it can still open its Resource.
    seen_permissions: std::collections::HashMap<String, ResourceId>,
}

impl EventEmitter<RequestArrived> for LibraryRequests {}
impl EventEmitter<ApprovalLinkResolved> for LibraryRequests {}
impl EventEmitter<ApprovalLinkDecided> for LibraryRequests {}

/// Whether `proposal` is one of the requests this model keeps.
const fn kept(proposal: &ContentProposal) -> bool {
    matches!(
        proposal.change,
        ProposedChange::Permissions(_) | ProposedChange::Source(_) | ProposedChange::Trust(_)
    )
}

impl LibraryRequests {
    /// The tools an agent's change to `resource_id` asked for, when a request waits.
    pub(crate) fn permission_request(&self, resource_id: &ResourceId) -> Option<&ContentProposal> {
        self.requests.iter().find(|proposal| {
            matches!(proposal.change, ProposedChange::Permissions(_))
                && proposal.target_id.as_deref() == Some(resource_id.as_str())
        })
    }

    /// The permissions waiting on `resource_id`'s files, when any do.
    pub(crate) fn waiting_files(&self, resource_id: &ResourceId) -> Option<&WaitingResource> {
        self.waiting
            .iter()
            .find(|resource| resource.resource_id == *resource_id)
    }

    /// Whether `resource_id` waits for a yes on more tools: its row's "Wants more tools".
    pub(crate) fn wants_more_tools(&self, resource_id: &ResourceId) -> bool {
        self.wanting_more_tools.contains(resource_id)
    }

    /// Rebuilds [`Self::wants_more_tools`]'s set from `requests` and `waiting`.
    fn index_wanting_more_tools(&mut self) {
        let requested = self.requests.iter().filter_map(|proposal| {
            matches!(proposal.change, ProposedChange::Permissions(_))
                .then_some(proposal.target_id.as_deref())
                .flatten()
                // A target that is not a Resource id names no row.
                .and_then(|target| ResourceId::try_new(target).ok())
        });
        let waiting = self
            .waiting
            .iter()
            .map(|resource| resource.resource_id.clone());
        self.wanting_more_tools = requested.chain(waiting).collect();
    }

    /// Whether any Resource's permissions wait, for tests.
    #[cfg(test)]
    pub(crate) const fn has_waiting_files(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// Proposed sources, oldest first.
    pub(crate) fn sources(&self) -> impl Iterator<Item = &ContentProposal> {
        self.requests
            .iter()
            .filter(|proposal| matches!(proposal.change, ProposedChange::Source(_)))
    }

    /// Command-line trust requests, oldest first.
    pub(crate) fn trust_requests(&self) -> impl Iterator<Item = &ContentProposal> {
        self.requests
            .iter()
            .filter(|proposal| matches!(proposal.change, ProposedChange::Trust(_)))
    }

    /// Whether the answer `key` names is in flight.
    pub(crate) fn is_answering(&self, key: &RequestKey) -> bool {
        self.answering.contains(key)
    }

    /// Whether the last answer `key` names changed nothing.
    pub(crate) fn answer_failed(&self, key: &RequestKey) -> bool {
        self.failed.contains(key)
    }

    /// Marks the answer `key` names in flight: its buttons wait.
    pub(crate) fn begin_answer(&mut self, key: RequestKey, cx: &mut Context<Self>) {
        self.failed.retain(|failed| *failed != key);
        if !self.answering.contains(&key) {
            self.answering.push(key);
        }
        cx.notify();
    }

    /// Ends the answer `key` names; `failed` says it changed nothing. What waits is read again,
    /// so an answered request goes.
    pub(crate) fn finish_answer(&mut self, key: RequestKey, failed: bool, cx: &mut Context<Self>) {
        self.answering.retain(|answering| *answering != key);
        if failed && !self.failed.contains(&key) {
            self.failed.push(key);
        }
        cx.notify();
        self.refresh_waiting(cx);
        if let Some(library) = &self.library {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .proposals_changed(library);
        }
    }

    /// Reads which Resources' permissions wait again, after the Library changed. The newest
    /// read wins.
    pub(crate) fn refresh_waiting(&mut self, cx: &mut Context<Self>) {
        let Some(library) = self.library.clone() else {
            return;
        };
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .read_waiting_approvals(&library, cx);
        self.waiting_task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(waiting) => this.receive_waiting(waiting, cx),
                Err(error) => tracing::warn!(%error, "could not read which permissions wait"),
            });
        }));
    }

    fn receive_waiting(&mut self, waiting: WaitingApprovals, cx: &mut Context<Self>) {
        if self.waiting == waiting.resources {
            return;
        }
        self.waiting = waiting.resources;
        self.index_wanting_more_tools();
        let waits = |key: &RequestKey| match key {
            RequestKey::Files(id) => self.waiting.iter().any(|row| row.resource_id == *id),
            RequestKey::Request(_) => true,
        };
        let failed = self
            .failed
            .iter()
            .filter(|key| waits(key))
            .cloned()
            .collect();
        self.failed = failed;
        cx.notify();
    }

    /// Lists `waiting` as the Library's Resources whose permissions wait, for view tests.
    #[cfg(test)]
    pub(crate) fn receive_test_waiting(
        &mut self,
        waiting: WaitingApprovals,
        cx: &mut Context<Self>,
    ) {
        self.receive_waiting(waiting, cx);
    }

    fn replace(&mut self, proposals: Proposals, cx: &mut Context<Self>) {
        let mut requests = proposals
            .content
            .into_iter()
            .filter(kept)
            .collect::<Vec<_>>();
        // Timestamps are RFC 3339 in UTC, so text order is time order.
        requests.sort_by(|left, right| left.created_at.cmp(&right.created_at));
        for request in &requests {
            if matches!(request.change, ProposedChange::Permissions(_))
                && let Some(target) = request
                    .target_id
                    .as_deref()
                    .and_then(|id| ResourceId::try_new(id).ok())
            {
                self.seen_permissions.insert(request.id.clone(), target);
            }
            let announces = matches!(
                request.change,
                ProposedChange::Source(_) | ProposedChange::Trust(_)
            );
            if announces && self.announced.insert(request.id.clone()) {
                cx.emit(RequestArrived(request.clone()));
            }
        }
        let listed = |key: &RequestKey| match key {
            RequestKey::Request(id) => requests.iter().any(|request| request.id == *id),
            RequestKey::Files(_) => true,
        };
        self.failed.retain(|key| listed(key));
        self.requests = requests;
        self.index_wanting_more_tools();
        cx.notify();
    }

    /// Lists `proposals` as the Library's requests, for view tests.
    #[cfg(test)]
    pub(crate) fn receive_test_proposals(
        &mut self,
        proposals: Vec<ContentProposal>,
        cx: &mut Context<Self>,
    ) {
        self.replace(Proposals { content: proposals }, cx);
    }

    /// Reads where `link`'s decision is made, now or once a Library is watched, and raises
    /// [`ApprovalLinkResolved`]. The newest link wins. Reading never answers anything.
    pub(crate) fn open_link(&mut self, link: ApprovalLink, cx: &Context<Self>) {
        self.pending_link = Some(link);
        self.resolve_pending_link(cx);
    }

    fn resolve_pending_link(&mut self, cx: &Context<Self>) {
        let Some(library) = self.library.clone() else {
            return;
        };
        let Some(link) = self.pending_link.take() else {
            return;
        };
        // A request this window saw is still known by its Resource once it is answered.
        let decided = match &link {
            ApprovalLink::Permissions(id) => self.seen_permissions.get(id).cloned(),
            ApprovalLink::ModelInvocation(_) | ApprovalLink::EvalBudget => None,
        };
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .resolve_approval_link(&library, link, cx);
        self.link_task = Some(cx.spawn(async move |this, cx| {
            let place = read.await.unwrap_or_else(|error| {
                tracing::warn!(%error, "could not read what an approval link names");
                ApprovalPlace::NothingWaiting
            });
            let _ = this.update(cx, |_, cx| match (place, decided) {
                (ApprovalPlace::NothingWaiting, Some(resource_id)) => {
                    cx.emit(ApprovalLinkDecided(resource_id));
                }
                (place, _) => cx.emit(ApprovalLinkResolved(place)),
            });
        }));
    }

    /// Keeps the requests current for `library`: read now, then after every change the CLI host
    /// or this app reports.
    pub(crate) fn watch(&mut self, library: LibraryId, cx: &mut Context<Self>) {
        self.requests.clear();
        self.watch_task = None;
        self.waiting.clear();
        self.wanting_more_tools.clear();
        self.answering.clear();
        self.failed.clear();
        self.library = Some(library.clone());
        self.refresh_waiting(cx);
        self.resolve_pending_link(cx);
        cx.notify();
        let supervisor = cx.global::<ApplicationSupervisor>().handle();
        let Some(changes) = supervisor.watch_proposals(&library) else {
            return;
        };
        self.watch_proposals(
            changes,
            move |cx| {
                cx.global::<ApplicationSupervisor>()
                    .handle()
                    .read_proposals(&library, cx)
            },
            cx,
        );
    }

    /// Reads the requests with `read` now, then after every wake-up on `changes`. A failed read
    /// (most often the Library's job admission, full for a moment while a save runs) is tried
    /// again after a short backoff, or sooner when a change arrives, rather than waiting for the
    /// next change.
    fn watch_proposals(
        &mut self,
        changes: async_channel::Receiver<()>,
        read: impl Fn(&mut App) -> Task<Result<Proposals, SupervisorRequestError>> + 'static,
        cx: &Context<Self>,
    ) {
        let watch = cx.spawn(async move |this, cx| {
            let mut failures = 0_u32;
            loop {
                let Ok(read) = this.update(cx, |_, cx| read(cx)) else {
                    return;
                };
                let proposals = read.await;
                failures = if proposals.is_ok() { 0 } else { failures + 1 };
                let retry = (1..=PROPOSAL_READ_RETRIES).contains(&failures);
                let updated = this.update(cx, |this, cx| match proposals {
                    Ok(proposals) => this.replace(proposals, cx),
                    Err(error) => tracing::warn!(%error, retry, "could not read requests"),
                });
                if updated.is_err() {
                    return;
                }
                let next_change = changes.recv();
                if retry {
                    let backoff = PROPOSAL_READ_RETRY_DELAY * 2_u32.pow(failures - 1);
                    let timer = cx.background_executor().timer(backoff);
                    futures::pin_mut!(next_change);
                    if let futures::future::Either::Left((Err(_), _)) =
                        futures::future::select(next_change, timer).await
                    {
                        return;
                    }
                } else if next_change.await.is_err() {
                    return;
                }
            }
        });
        self.watch_task = Some(watch);
    }
}

#[cfg(test)]
#[path = "library_requests_tests.rs"]
mod tests;
