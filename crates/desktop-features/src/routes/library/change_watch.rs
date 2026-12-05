//! Timing a change's feedback ([`Milestone::ChangeShown`]). With diagnostics on, the window
//! remembers the change it last submitted and records when its views first hold the change's
//! expected result, the frame that draws it following: its Resources gone from the Library
//! list and from every source Settings › Sources lists (a Delete), or every one the list shows
//! marked as the switch leaves it (Turn off, Turn on). Nothing is remembered while diagnostics
//! are off.

use super::LibrarySessionController;
use desktop_app::diagnostics::{self, Milestone};
use domain::identifiers::ResourceId;
use engine::mutations::LibraryMutation;
use engine::read_models::ResourcePage;
use engine::upstream::UpstreamSourceStatus;
use gpui::App;

/// The change a window submitted last, until a frame shows its result.
pub(super) struct ChangeWatch {
    resource_ids: Vec<ResourceId>,
    shown: Shown,
}

/// What shows a change's result.
#[derive(Clone, Copy)]
enum Shown {
    /// None of its Resources is listed anywhere.
    Deleted,
    /// Every one of its Resources the list shows is off (`true`) or on.
    Off(bool),
}

impl ChangeWatch {
    /// The watch for `mutation`, when diagnostics are on and it is a change with a result the
    /// views show.
    pub(super) fn of(mutation: &LibraryMutation) -> Option<Self> {
        if !diagnostics::enabled() {
            return None;
        }
        let (resource_ids, shown) = match mutation {
            LibraryMutation::DeleteResource { plan } => {
                (vec![plan.resource_id.clone()], Shown::Deleted)
            }
            LibraryMutation::DeleteResources { plans } => (
                plans.iter().map(|plan| plan.resource_id.clone()).collect(),
                Shown::Deleted,
            ),
            LibraryMutation::TurnOff { resource_ids } => (resource_ids.clone(), Shown::Off(true)),
            LibraryMutation::TurnOn { resource_ids } => (resource_ids.clone(), Shown::Off(false)),
            _ => return None,
        };
        Some(Self {
            resource_ids,
            shown,
        })
    }

    /// Whether the shown `page` and `sources` show the change's result.
    fn shown_in(&self, page: Option<&ResourcePage>, sources: &[UpstreamSourceStatus]) -> bool {
        let listed = page
            .into_iter()
            .flat_map(|page| &page.entries)
            .filter(|entry| self.resource_ids.contains(&entry.id));
        match self.shown {
            Shown::Deleted => {
                listed.count() == 0
                    && !sources.iter().any(|source| {
                        source
                            .members
                            .iter()
                            .any(|member| self.resource_ids.contains(&member.resource_id))
                    })
            }
            Shown::Off(off) => {
                let mut listed = listed.peekable();
                listed.peek().is_some() && listed.all(|entry| entry.off == off)
            }
        }
    }
}

impl LibrarySessionController {
    /// Starts timing the feedback of `mutation`, which the window is about to submit.
    pub(super) fn watch_change(&mut self, mutation: &LibraryMutation) {
        if let Some(watch) = ChangeWatch::of(mutation) {
            self.change_watch = Some(watch);
        }
    }

    /// Records [`Milestone::ChangeShown`] once the views hold the watched change's result.
    pub(super) fn check_change_watch(&mut self, cx: &App) {
        let Some(watch) = &self.change_watch else {
            return;
        };
        let route = self.library_route.read(cx);
        let page = route.projected_resource_rows().map(|(page, _)| page);
        let sources = super::super::pending_projection::project_sources(
            self.sources.read(cx).statuses(),
            route.pending_changes(),
        );
        if !watch.shown_in(page.as_deref(), &sources) {
            return;
        }
        self.change_watch = None;
        // Recorded as the views take the result in: the frame that draws it follows, and the
        // verify runner draws without frame callbacks.
        diagnostics::event(Milestone::ChangeShown);
    }
}
