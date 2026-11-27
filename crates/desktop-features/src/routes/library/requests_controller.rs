//! Answers to what waits for the user's yes, from where each request shows: Allow and Don't allow
//! on a Resource's banner (tools an agent's change asked for, or permissions left waiting on its
//! files), and Review and Dismiss on a proposed source or a command-line trust request. Answers
//! go through the write FIFO as the app, never optimistically; a request goes once the Library
//! no longer lists it.

use super::LibrarySessionController;
use crate::routes::library::git_sheet_preview::SourceRequestRef;
use crate::routes::library::library_requests::RequestKey;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::request_presenters::{
    PendingAnswer, REVIEW, pending_answer, request_line, review_label,
};
use domain::content_proposal::{ContentProposal, ProposedChange};
use domain::identifiers::ResourceId;
use engine::contexts::ContextMutation;
use engine::install_preview::InstallDecision;
use engine::mutations::LibraryMutation;
use gpui::{Context, Window};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;

/// Keys a request's notification, so one request shows one at a time.
struct RequestNoticeId;

/// The user's answer on a Resource's banner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Answer {
    Allow,
    DontAllow,
}

impl LibrarySessionController {
    /// Allow or Don't allow on `resource_id`'s banner: the tools an agent's change asked for
    /// when a request waits, otherwise every file whose permissions wait, at the digests read.
    pub(crate) fn answer_resource_request(
        &self,
        resource_id: &ResourceId,
        answer: Answer,
        cx: &mut Context<Self>,
    ) {
        let requests = self.requests.read(cx);
        let Some(pending) = pending_answer(requests, resource_id) else {
            return;
        };
        let key = pending.key();
        if requests.is_answering(&key) {
            return;
        }
        match (pending, answer) {
            (PendingAnswer::Request(request), Answer::Allow) => {
                let mutation = LibraryMutation::AllowRequestedPermissions {
                    request_id: request.id.clone(),
                };
                self.submit_answer(key, mutation, cx);
            }
            (PendingAnswer::Request(request), Answer::DontAllow) => {
                let id = request.id.clone();
                self.dismiss_request(key, id, cx);
            }
            (PendingAnswer::Files(waiting), answer) => {
                let files = waiting
                    .decisions
                    .iter()
                    .flat_map(InstallDecision::approvals)
                    .collect::<Vec<_>>();
                let mutation = match answer {
                    Answer::Allow => LibraryMutation::ApproveFiles {
                        resource_id: resource_id.clone(),
                        approvals: files,
                        request_id: None,
                    },
                    Answer::DontAllow => LibraryMutation::DeclineFiles {
                        resource_id: resource_id.clone(),
                        declines: files,
                    },
                };
                self.submit_answer(key, mutation, cx);
            }
        }
    }

    /// Submits `mutation` as the answer `key` names, and ends it once the Library answers.
    fn submit_answer(&self, key: RequestKey, mutation: LibraryMutation, cx: &mut Context<Self>) {
        let requests = self.requests.clone();
        let operation = match self.session.submit_mutation(mutation) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "could not submit an answer");
                requests.update(cx, |requests, cx| requests.finish_answer(key, true, cx));
                return;
            }
        };
        requests.update(cx, |requests, cx| requests.begin_answer(key.clone(), cx));
        let (admission, receiver) = operation.into_parts();
        cx.spawn(async move |this, cx| {
            let result = receiver.recv().await;
            let _ = this.update(cx, |this, cx| {
                // A switch watches the new Library; this answer is not its.
                if !this.session.same_library(admission) {
                    return;
                }
                let failed = match result {
                    Ok(LibraryMutationUpdate::Completed { read_model, .. }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_status(read_model);
                        });
                        this.request_library_resource_page(cx);
                        false
                    }
                    Ok(LibraryMutationUpdate::Error(error)) => {
                        tracing::warn!(%error, "an answer changed nothing");
                        true
                    }
                    Err(_) => true,
                };
                requests.update(cx, |requests, cx| requests.finish_answer(key, failed, cx));
            });
        })
        .detach();
    }

    /// Removes the request `id` without running anything: Don't allow on tools an agent asked
    /// for, or Dismiss on a proposed source or a trust request.
    fn dismiss_request(&self, key: RequestKey, id: String, cx: &mut Context<Self>) {
        let requests = self.requests.clone();
        let Some(receiver) = self
            .request_handle()
            .and_then(|handle| handle.mutate_context(ContextMutation::DismissProposal { id }))
        else {
            requests.update(cx, |requests, cx| requests.finish_answer(key, true, cx));
            return;
        };
        requests.update(cx, |requests, cx| requests.begin_answer(key.clone(), cx));
        cx.spawn(async move |_, cx| {
            let failed = receiver.recv().await.is_err();
            if failed {
                tracing::warn!("could not dismiss a request");
            }
            requests.update(cx, |requests, cx| requests.finish_answer(key, failed, cx));
        })
        .detach();
    }

    /// Dismiss on a proposed source or a command-line trust request.
    pub(crate) fn dismiss_listed_request(&self, request: &ContentProposal, cx: &mut Context<Self>) {
        let key = RequestKey::Request(request.id.clone());
        if self.requests.read(cx).is_answering(&key) {
            return;
        }
        self.dismiss_request(key, request.id.clone(), cx);
    }

    /// Review on a proposed source (Add from Git, filled in; it only fetches, and the install
    /// that follows answers it) or a command-line trust request (the install or permission
    /// review it asked for, read again now).
    pub(crate) fn review_request(
        &mut self,
        request: &ContentProposal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &request.change {
            ProposedChange::Source(source) => self.open_proposed_source(
                SourceRequestRef {
                    id: request.id.clone(),
                    actor: request.actor.clone(),
                },
                source.clone(),
                window,
                cx,
            ),
            ProposedChange::Trust(_) => self.open_trust_request(request, window, cx),
            ProposedChange::Permissions(_) => {}
        }
    }

    /// Announces a proposed source or a command-line trust request once, when it first arrives:
    /// "Claude wants to add acme/skills as a source" with Review. It stays listed in Settings
    /// until answered, so closing the notification loses nothing.
    pub(crate) fn announce_request(
        request: &ContentProposal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(line) = request_line(request) else {
            return;
        };
        let controller = cx.weak_entity();
        let label = review_label(request);
        let key = gpui::SharedString::from(request.id.clone());
        let request = std::rc::Rc::new(request.clone());
        let notification = Notification::info(line).action(move |_, _, _| {
            let controller = controller.clone();
            let request = std::rc::Rc::clone(&request);
            Button::new("request-notice-review")
                .label(REVIEW)
                .accessibility_label(label.clone())
                .on_click(move |_, window, cx| {
                    let _ = controller.update(cx, |controller, cx| {
                        controller.review_request(&request, window, cx);
                    });
                })
        });
        window.push_notification(notification.id1::<RequestNoticeId>(key), cx);
    }
}
