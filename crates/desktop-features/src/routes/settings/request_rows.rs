//! The requests that are not about one Resource, listed where they belong until answered: a
//! source an agent proposed in Settings › Sources, and a trust request from the command line in
//! Settings › Agents. Each also raised a notification when it arrived; these rows keep it from
//! being lost once that notification is gone. Review opens the request's own review (Add from
//! Git, or the install review); Dismiss or Don't allow removes it without running anything.

use super::settings_view::SettingsGroup;
use super::settings_view::{settings_panel, settings_row_with_leading};
use crate::routes::library::install_sheet_presenters::DONT_ALLOW;
use crate::routes::library::library_requests::RequestKey;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::library::request_presenters::{
    ANSWER_FAILED, DISMISS, REVIEW, request_line, review_label,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::muted_line;
use domain::content_proposal::ContentProposal;
use domain::trust::visible_text;
use gpui::{App, Entity, Role, SharedString, prelude::*};
use gpui_base::TestSupportExt as _;
use gpui_component::{Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};

/// Which requests a page lists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RequestList {
    /// Sources an agent or the command line proposed (Settings › Sources).
    Sources,
    /// Trust requests from the command line (Settings › Agents).
    Trust,
}

impl RequestList {
    /// The group's heading.
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Sources => "Suggested sources",
            Self::Trust => "Requests from the command line",
        }
    }

    /// The prefix of every element id in the group.
    const fn prefix(self) -> &'static str {
        match self {
            Self::Sources => "source-request",
            Self::Trust => "trust-request",
        }
    }

    /// The button that turns a request down: Dismiss a suggested source; Don't allow a trust
    /// request.
    const fn decline(self) -> &'static str {
        match self {
            Self::Sources => DISMISS,
            Self::Trust => DONT_ALLOW,
        }
    }
}

/// The group of `list`'s requests, or `None` while none waits.
pub(crate) fn request_rows(
    list: RequestList,
    library: &Entity<LibrarySessionController>,
    cx: &App,
) -> Option<SettingsGroup> {
    let requests = library.read(cx).requests().read(cx);
    let waiting = match list {
        RequestList::Sources => requests.sources().cloned().collect::<Vec<_>>(),
        RequestList::Trust => requests.trust_requests().cloned().collect(),
    };
    if waiting.is_empty() {
        return None;
    }
    let rows = waiting.into_iter().enumerate().map(|(index, request)| {
        let key = RequestKey::Request(request.id.clone());
        let answering = requests.is_answering(&key);
        let failed = requests.answer_failed(&key);
        request_row(list, index, request, answering, failed, library, cx)
    });
    Some(settings_panel(list.title(), None).children(rows.collect::<Vec<_>>()))
}

/// One request: what it asks, then Review and Dismiss (or Don't allow).
fn request_row(
    list: RequestList,
    index: usize,
    request: ContentProposal,
    answering: bool,
    failed: bool,
    library: &Entity<LibrarySessionController>,
    cx: &App,
) -> gpui::AnyElement {
    let prefix = list.prefix();
    let line = request_line(&request).unwrap_or_else(|| visible_text(&request.title));
    let name = visible_text(&request.title);
    let request = std::rc::Rc::new(request);
    let review = {
        let library = library.clone();
        let request = std::rc::Rc::clone(&request);
        app_button(
            SharedString::from(format!("{prefix}-review-{index}")),
            ButtonRole::Primary,
        )
        .label(REVIEW)
        .accessibility_label(review_label(&request))
        .small()
        .disabled(answering)
        .on_click(move |_, window, cx| {
            library.update(cx, |library, cx| {
                library.review_request(&request, window, cx);
            });
        })
    };
    let decline = {
        let library = library.clone();
        let request = std::rc::Rc::clone(&request);
        app_button(
            SharedString::from(format!("{prefix}-dismiss-{index}")),
            ButtonRole::Neutral,
        )
        .label(list.decline())
        .accessibility_label(format!("{} {name}", list.decline()))
        .small()
        .loading(answering)
        .disabled(answering)
        .on_click(move |_, _, cx| {
            library.update(cx, |library, cx| {
                library.dismiss_listed_request(&request, cx);
            });
        })
    };
    v_flex()
        .gap_1()
        .child(
            settings_row_with_leading(
                SharedString::from(format!("{prefix}-{index}")),
                line,
                None,
                Icon::new(match list {
                    RequestList::Sources => IconName::Globe,
                    RequestList::Trust => IconName::SquareTerminal,
                })
                .small(),
                h_flex().gap_2().child(decline).child(review),
                cx,
            )
            .test_support(),
        )
        .when(failed, |this| {
            this.child(
                muted_line(
                    SharedString::from(format!("{prefix}-failed-{index}")),
                    ANSWER_FAILED,
                    cx,
                )
                .role(Role::Status),
            )
        })
        .into_any_element()
}
