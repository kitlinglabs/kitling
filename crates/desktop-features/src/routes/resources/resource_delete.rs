//! Deleting Resources from the Resources route and Usage, and removing Kitling's own copy at
//! a Target a harness plugin provides (S4b). Delete reads each Resource's deletion plan first,
//! then shows the Delete sheet naming where it removes from (docs/library-clarity-plan.md,
//! Phase 2); Remove copy asks, plans, and submits. Each is checked against the version it
//! started from.

use crate::presenters::user_operation_error;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::open_sheet_dialog;
use crate::routes::library::sheet_dialogs::Sheet;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use crate::routes::resources::delete_sheet_presenters::{
    COULDNT_CHECK, MemberReview, SheetAction, SheetMember,
};
use crate::routes::resources::delete_sheet_view::DeleteSheetView;
use crate::routes::resources::resource_presenters::{
    COPY_CHANGED, COPY_NOT_REMOVED, PluginCopyPhase, PluginCopyRemoval, remove_copy_prompt_detail,
};
use crate::routes::resources::resource_route::{ResourceRoute, ResourceRouteEvent};
use desktop_app::diagnostics::{self, Milestone};
use desktop_app::library_session;
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;
use engine::{
    insights::deletion::ResourceDeletionPlan,
    mutations::{LibraryMutation, MutationOutcome},
};
use gpui::{App, AppContext as _, Context, PromptButton, PromptLevel, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;
use std::path::{Path, PathBuf};

const SELECT_FIRST: &str = "Select a resource and wait for its details to load.";
const CHANGE_PENDING: &str = "This one already has a change in progress.";
const LIBRARY_LOADING: &str = "Your Library is still loading. Try again in a moment.";
const COULDNT_READ_MEMBERS: &str = "Couldn’t read what it brought. Try again in a moment.";
const LIBRARY_BUSY: &str = "Your Library is busy. Try again in a moment.";
const CHANGED_BEFORE_DELETION: &str = "It changed before deletion started. Refresh and try again.";
const CHANGED_WHILE_REVIEWED: &str =
    "The item changed while its deletion was being reviewed. Refresh and try again.";

/// What a Delete acts on: one Resource at the version the person was shown, and the name and
/// kind its sheet and notice use. The Library's comes from its selected detail; Usage's from a
/// row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeletionTarget {
    pub(crate) resource_id: ResourceId,
    pub(crate) precondition: domain::lineage::Precondition,
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
}

impl DeletionTarget {
    pub(crate) fn from_detail(detail: &engine::read_models::ResourceDetail) -> Self {
        Self {
            resource_id: detail.resource.id.clone(),
            precondition: detail.precondition(),
            name: detail.resource.name.clone(),
            kind: detail.resource.kind,
        }
    }

    /// A listed row's target, at the head the list read saw; none for a row it did not read.
    pub(crate) fn from_entry(entry: &engine::read_models::ResourceListEntry) -> Option<Self> {
        Some(Self {
            resource_id: entry.id.clone(),
            precondition: entry.head.as_ref()?.precondition(),
            name: entry.name.clone(),
            kind: entry.kind,
        })
    }
}

/// A member of a source that Remove deletes with it ("Delete 4 everywhere"): its current
/// version is read before the Delete sheet opens on it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceMemberTarget {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
}

impl From<&engine::insights::usage_overview::UsageRow> for DeletionTarget {
    fn from(row: &engine::insights::usage_overview::UsageRow) -> Self {
        Self {
            resource_id: row.resource_id.clone(),
            precondition: row.precondition.clone(),
            name: row.name.clone(),
            kind: row.kind,
        }
    }
}

#[derive(Clone)]
struct ResourceDeletionContext {
    admission: library_session::LibraryOperationAdmission,
    data_root: PathBuf,
    resource_id: ResourceId,
    precondition: domain::lineage::Precondition,
    /// Whether the target is the Library's selection, whose detail is the latest version the
    /// window holds of it. A target from elsewhere (Usage) is checked against its plan alone.
    follows_selection: bool,
}

impl ResourceDeletionContext {
    fn session_matches(&self, route: &ResourceRoute, cx: &App) -> bool {
        let library = route.library.read(cx);
        library.session().same_library(self.admission)
            && library.data_root() == Some(self.data_root.as_path())
    }

    /// Whether the target is still the version the person was shown: the session is the same,
    /// and the latest detail the window holds of a selected target has the target's
    /// precondition (a re-open or a new selection drops it, so a Delete says so).
    fn still_matches(&self, route: &ResourceRoute, cx: &App) -> bool {
        self.session_matches(route, cx)
            && (!self.follows_selection
                || route.selected_detail().is_some_and(|detail| {
                    detail.resource.id == self.resource_id
                        && detail.precondition() == self.precondition
                }))
    }

    fn plan_matches(&self, plan: &ResourceDeletionPlan) -> bool {
        plan.resource_id == self.resource_id && plan.precondition == self.precondition
    }
}

/// Why a requested deletion plan cannot be used.
enum PlanFailure {
    /// The plan is for another Resource or version.
    Changed,
    /// The request failed; the technical reason.
    Failed(String),
}

/// A sheet member's current version, read to ask for its plan again.
enum CurrentVersion {
    /// Its head and bundle; `None` when it has none (gone) or the read was refused.
    Read(Option<domain::lineage::Precondition>),
    /// The read failed.
    Unreadable,
}

/// What a deletion the Library did not admit says.
const fn submission_refused(
    error: library_session::LibraryMutationSubmissionError,
) -> &'static str {
    match error {
        library_session::LibraryMutationSubmissionError::LibraryUnavailable => LIBRARY_LOADING,
        library_session::LibraryMutationSubmissionError::LibraryBusy => LIBRARY_BUSY,
    }
}

fn deletion_removed_current_selection(selected: Option<&ResourceId>, deleted: &ResourceId) -> bool {
    selected == Some(deleted)
}

/// What the Library answered for `context`'s plan.
fn plan_reply(
    context: &ResourceDeletionContext,
    reply: Option<Result<ResourceDeletionPlan, engine::errors::RequestError>>,
) -> Result<ResourceDeletionPlan, PlanFailure> {
    match reply {
        Some(Ok(plan)) if context.plan_matches(&plan) => Ok(plan),
        // The Library holds a newer version than the one asked about.
        Some(Ok(_) | Err(engine::errors::RequestError::Stale { .. })) => Err(PlanFailure::Changed),
        Some(Err(error)) => Err(PlanFailure::Failed(
            crate::presenters::request_error_message(&error),
        )),
        None => Err(PlanFailure::Failed(
            "The Library answered fewer plans than it was asked for".to_owned(),
        )),
    }
}

/// The steps every deletion shares.
impl ResourceRoute {
    /// The selection's Resource, version, and Library, or why nothing can be deleted now.
    fn deletion_context(&self, cx: &App) -> Result<ResourceDeletionContext, &'static str> {
        let detail = self.selected_detail().ok_or(SELECT_FIRST)?;
        self.target_deletion_context(&DeletionTarget::from_detail(detail), true, cx)
    }

    /// `target`'s deletion context, or why it cannot be deleted now.
    fn target_deletion_context(
        &self,
        target: &DeletionTarget,
        follows_selection: bool,
        cx: &App,
    ) -> Result<ResourceDeletionContext, &'static str> {
        if self
            .library_route
            .read(cx)
            .resource_mutation_pending(&target.resource_id)
        {
            return Err(CHANGE_PENDING);
        }
        let library = self.library.read(cx);
        let data_root = library
            .data_root()
            .map(Path::to_path_buf)
            .ok_or(LIBRARY_LOADING)?;
        Ok(ResourceDeletionContext {
            admission: library.session().begin_operation(),
            data_root,
            resource_id: target.resource_id.clone(),
            precondition: target.precondition.clone(),
            follows_selection,
        })
    }

    /// Asks for a fresh deletion plan for `context` and hands `on_plan` the reply, or `None`
    /// when the selection moved on meanwhile. A plan for another Resource or version is
    /// [`PlanFailure::Changed`].
    fn request_deletion_plan(
        &self,
        context: &ResourceDeletionContext,
        window: &Window,
        cx: &Context<Self>,
        on_plan: impl FnOnce(
            &mut Self,
            Option<Result<ResourceDeletionPlan, PlanFailure>>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) -> Result<(), &'static str> {
        self.request_deletion_plans(
            vec![context.clone()],
            window,
            cx,
            move |this, mut replies, window, cx| {
                on_plan(this, replies.pop().flatten(), window, cx);
            },
        )
    }

    /// Asks for a fresh deletion plan for each of `contexts`, all in one request, and hands
    /// `on_plans` a reply for each, in order: `None` for one whose selection moved on
    /// meanwhile, and [`PlanFailure::Changed`] for a plan of another Resource or version.
    fn request_deletion_plans(
        &self,
        contexts: Vec<ResourceDeletionContext>,
        window: &Window,
        cx: &Context<Self>,
        on_plans: impl FnOnce(
            &mut Self,
            Vec<Option<Result<ResourceDeletionPlan, PlanFailure>>>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) -> Result<(), &'static str> {
        let subscription = self
            .library
            .read(cx)
            .session()
            .subscription()
            .ok_or(LIBRARY_LOADING)?;
        let receiver = subscription
            .request_resource_deletion_plans(
                contexts
                    .iter()
                    .map(|context| (context.resource_id.clone(), context.precondition.clone()))
                    .collect(),
            )
            .ok_or(LIBRARY_BUSY)?;
        cx.spawn_in(window, async move |view, cx| {
            let result = receiver.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                // A request that failed as a whole fails each member alike.
                let mut replies = match result {
                    Ok(replies) => replies,
                    Err(error) => vec![Err(error); contexts.len()],
                }
                .into_iter();
                let replies = contexts
                    .iter()
                    .map(|context| {
                        let reply = replies.next();
                        context
                            .still_matches(this, cx)
                            .then(|| plan_reply(context, reply))
                    })
                    .collect();
                on_plans(this, replies, window, cx);
            });
        })
        .detach();
        Ok(())
    }

    /// Submits a deletion `mutation`, whose Resources show their expected result and are busy
    /// from here, and hands `on_result` its update unless the Library moved on meanwhile.
    fn submit_deletion(
        &self,
        mutation: LibraryMutation,
        context: &ResourceDeletionContext,
        window: &Window,
        cx: &mut Context<Self>,
        on_result: impl FnOnce(
            &mut Self,
            Result<LibraryMutationUpdate, String>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) -> Result<(), &'static str> {
        let (_, receiver) =
            submit_resource_mutation(&self.library, mutation, cx).map_err(submission_refused)?;
        let context = context.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| "This action was cancelled".to_owned());
            let _ = view.update_in(cx, |this, window, cx| {
                if !context.session_matches(this, cx) {
                    return;
                }
                on_result(this, result, window, cx);
            });
        })
        .detach();
        Ok(())
    }
}

/// The Delete sheet: opened with every plan on its way, then Delete, Check again, or Cancel.
impl ResourceRoute {
    pub(crate) fn request_resource_deletion(&self, window: &mut Window, cx: &mut Context<Self>) {
        diagnostics::event(Milestone::DeleteSheetRequested);
        let target = self.selected_detail().map(DeletionTarget::from_detail);
        match self.deletion_context(cx) {
            Ok(context) => {
                if let Some(target) = target {
                    self.ask_to_delete(vec![(target, context)], None, window, cx);
                }
            }
            Err(message) => window.push_notification(Notification::error(message), cx),
        }
    }

    /// Delete of Resources the Library has not selected (Usage): the same sheet, plans, and
    /// notices as the Library's Delete, each checked against its target's version instead.
    /// Several name the harnesses in `unreported` that can't say whether they use them.
    pub(crate) fn request_targets_deletion(
        &self,
        targets: Vec<DeletionTarget>,
        unreported: &[domain::harness::HarnessId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        diagnostics::event(Milestone::DeleteSheetRequested);
        self.ask_to_delete_targets(targets, unreported, window, cx);
    }

    fn ask_to_delete_targets(
        &self,
        targets: Vec<DeletionTarget>,
        unreported: &[domain::harness::HarnessId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        let members = match targets
            .into_iter()
            .map(|target| {
                self.target_deletion_context(&target, false, cx)
                    .map(|context| (target, context))
            })
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(members) => members,
            Err(message) => {
                window.push_notification(Notification::error(message), cx);
                return;
            }
        };
        let unreported = (members.len() > 1)
            .then(|| {
                let names = unreported
                    .iter()
                    .map(|harness| runtime::harness_catalog::display_name(*harness))
                    .collect::<Vec<_>>();
                crate::routes::usage::usage_presenters::unreported_line(&names)
            })
            .flatten();
        self.ask_to_delete(members, unreported, window, cx);
    }

    /// Remove › Delete N everywhere: reads each member's current version, then opens the same
    /// Delete sheet on them all. The source goes with its last member. A member whose version
    /// can't be read (gone already, or refused) is left out and keeps the source; when none can
    /// be, a notice says so. The reads go one at a time: the Library's revision-read queue holds
    /// a bounded number of Resources, and a large source has more members than that.
    pub(crate) fn request_source_deletion(
        &self,
        members: Vec<SourceMemberTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        diagnostics::event(Milestone::DeleteSheetRequested);
        let Some(handle) = self.library.read(cx).request_handle() else {
            window.push_notification(Notification::error(LIBRARY_LOADING), cx);
            return;
        };
        cx.spawn_in(window, async move |route, cx| {
            let mut targets = Vec::with_capacity(members.len());
            for member in members {
                let Some(receiver) =
                    handle.request_resource_revisions(member.resource_id.clone(), 1)
                else {
                    tracing::warn!("a source member's version read was refused");
                    continue;
                };
                let head = match receiver.recv().await {
                    Ok(revisions) => revisions.into_iter().next(),
                    Err(error) => {
                        tracing::warn!(?error, "a source member's version could not be read");
                        None
                    }
                };
                if let Some(revision) = head {
                    let (head, content) = revision.into_parts();
                    targets.push(DeletionTarget {
                        resource_id: member.resource_id,
                        precondition: domain::lineage::Precondition::HeadAndBundle {
                            head,
                            bundle_digest: content.bundle_digest,
                        },
                        name: member.name,
                        kind: member.kind,
                    });
                }
            }
            let _ = route.update_in(cx, |route, window, cx| {
                if targets.is_empty() {
                    window.push_notification(Notification::error(COULDNT_READ_MEMBERS), cx);
                } else {
                    route.ask_to_delete_targets(targets, &[], window, cx);
                }
            });
        })
        .detach();
    }

    /// Reads every member's plan and opens the Delete sheet on them while they answer.
    fn ask_to_delete(
        &self,
        members: Vec<(DeletionTarget, ResourceDeletionContext)>,
        unreported: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.library.read(cx).sheet_open(cx) {
            return;
        }
        let projects = self.library_route.read(cx).model().projects.clone();
        let count = members.len();
        let members = members
            .into_iter()
            .map(|(target, context)| {
                let member = SheetMember {
                    name: target.name,
                    kind: target.kind,
                    review: MemberReview::Loading,
                };
                (member, context)
            })
            .collect();
        let home = crate::routes::resources::resource_presenters::display_home(cx);
        let generation = self.delete_sheet.update(cx, |sheet, _| {
            sheet.open(members, unreported, projects, home)
        });
        if count > 0 {
            self.read_member_plans(generation, (0..count).collect(), false, false, window, cx);
        }
        self.show_delete_sheet(window, cx);
    }

    fn show_delete_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = self.delete_sheet.clone();
        let route = cx.entity().downgrade();
        let body = cx.new(|cx| DeleteSheetView::body(sheet.clone(), route.clone(), cx));
        let footer = cx.new(|cx| DeleteSheetView::footer(sheet.clone(), route.clone(), cx));
        let cancel = footer.read(cx).cancel_focus().clone();
        let dialogs = self.library.read(cx).sheet_dialogs().clone();
        let title = sheet.clone();
        open_sheet_dialog(
            &dialogs,
            Sheet::Delete,
            window,
            cx,
            body,
            footer.into(),
            move |cx| title.read(cx).title().into(),
            // Return presses the focused button only; the dialog's own Return does nothing.
            |_, _| false,
            move |_, cx| {
                sheet.update(cx, |sheet, _| sheet.close());
                true
            },
        );
        // The destructive button is never the default.
        cancel.focus(window, cx);
    }

    /// Reads the plans of the members at `indices` for the read `generation` (the first one,
    /// or a re-read), all in one request. The members asked about a version the Library no
    /// longer holds are asked again once, together, at their current versions (`followed` once
    /// they have been): the Library keeps one plan request waiting, so separate requests would
    /// replace each other.
    fn read_member_plans(
        &self,
        generation: u64,
        indices: Vec<usize>,
        recheck: bool,
        followed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(contexts) = indices
            .iter()
            .map(|index| self.delete_sheet.read(cx).contexts().get(*index).cloned())
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        let Some(first) = contexts.first().cloned() else {
            return;
        };
        let requested = self.request_deletion_plans(contexts, window, cx, {
            let indices = indices.clone();
            move |this, replies, window, cx| {
                let mut changed = Vec::new();
                for (index, reply) in indices.into_iter().zip(replies) {
                    let review = match reply {
                        Some(Ok(plan)) => MemberReview::Planned(plan),
                        Some(Err(PlanFailure::Failed(error))) => {
                            tracing::warn!(error, "a deletion plan could not be read");
                            MemberReview::Failed(COULDNT_CHECK.to_owned())
                        }
                        Some(Err(PlanFailure::Changed)) => {
                            changed.push(index);
                            continue;
                        }
                        // The session or the selection moved on: the sheet ends.
                        None => {
                            let notice = first
                                .session_matches(this, cx)
                                .then_some(CHANGED_BEFORE_DELETION);
                            this.end_delete_sheet(generation, notice, window, cx);
                            return;
                        }
                    };
                    this.answer_member(generation, index, recheck, review, window, cx);
                }
                if followed {
                    for index in changed {
                        this.member_changed(generation, index, recheck, window, cx);
                    }
                } else if !changed.is_empty() {
                    this.follow_member_changes(generation, changed, recheck, window, cx);
                }
            }
        });
        if let Err(message) = requested {
            for index in indices {
                let review = MemberReview::Failed(message.to_owned());
                self.answer_member(generation, index, recheck, review, window, cx);
            }
        }
    }

    /// The members at `indices` were asked about versions the Library no longer holds (Usage
    /// rows read before they changed): reads each one's current version, then asks again for
    /// them all in one request at those, and the sheet says "This changed since you opened
    /// it." so nothing goes without another press.
    fn follow_member_changes(
        &self,
        generation: u64,
        indices: Vec<usize>,
        recheck: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.library.read(cx).request_handle() else {
            for index in indices {
                self.member_changed(generation, index, recheck, window, cx);
            }
            return;
        };
        let members = indices
            .into_iter()
            .filter_map(|index| {
                let context = self.delete_sheet.read(cx).contexts().get(index)?;
                Some((index, context.resource_id.clone()))
            })
            .collect::<Vec<_>>();
        cx.spawn_in(window, async move |view, cx| {
            // One at a time: the Library's revision-read queue holds a bounded number of
            // Resources.
            let mut versions = Vec::with_capacity(members.len());
            for (index, resource_id) in members {
                let version = match handle.request_resource_revisions(resource_id, 1) {
                    Some(receiver) => match receiver.recv().await {
                        Ok(revisions) => {
                            CurrentVersion::Read(revisions.into_iter().next().map(|revision| {
                                let (head, content) = revision.into_parts();
                                domain::lineage::Precondition::HeadAndBundle {
                                    head,
                                    bundle_digest: content.bundle_digest,
                                }
                            }))
                        }
                        Err(error) => {
                            tracing::warn!(
                                ?error,
                                "a deleted member's current version could not be read"
                            );
                            CurrentVersion::Unreadable
                        }
                    },
                    None => CurrentVersion::Read(None),
                };
                versions.push((index, version));
            }
            let _ = view.update_in(cx, |this, window, cx| {
                let mut followed = Vec::new();
                for (index, version) in versions {
                    let current = match version {
                        CurrentVersion::Read(current) => current,
                        CurrentVersion::Unreadable => {
                            let review = MemberReview::Failed(COULDNT_CHECK.to_owned());
                            this.answer_member(generation, index, recheck, review, window, cx);
                            continue;
                        }
                    };
                    let follows = current.is_some_and(|current| {
                        this.delete_sheet.update(cx, |sheet, cx| {
                            let follows = sheet.follow_change(generation, index, current);
                            if follows {
                                cx.notify();
                            }
                            follows
                        })
                    });
                    if follows {
                        followed.push(index);
                    } else {
                        this.member_changed(generation, index, recheck, window, cx);
                    }
                }
                if !followed.is_empty() {
                    this.read_member_plans(generation, followed, recheck, true, window, cx);
                }
            });
        })
        .detach();
    }

    /// Member `index` changed and could not be followed: a bulk Delete keeps going without it,
    /// a single one ends saying so.
    fn member_changed(
        &self,
        generation: u64,
        index: usize,
        recheck: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.delete_sheet.read(cx).members().len() > 1 {
            let review = MemberReview::Failed(CHANGED_WHILE_REVIEWED.to_owned());
            self.answer_member(generation, index, recheck, review, window, cx);
        } else {
            self.end_delete_sheet(generation, Some(CHANGED_WHILE_REVIEWED), window, cx);
        }
    }

    fn answer_member(
        &self,
        generation: u64,
        index: usize,
        recheck: bool,
        review: MemberReview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !recheck {
            self.delete_sheet.update(cx, |sheet, cx| {
                if sheet.accept(generation, index, review) {
                    if sheet.ready() {
                        diagnostics::event(Milestone::DeleteSheetReady);
                    }
                    cx.notify();
                }
            });
            return;
        }
        let ended = self.delete_sheet.update(cx, |sheet, cx| {
            let ended = sheet.accept_recheck(generation, index, review);
            cx.notify();
            ended
        });
        if ended == Some((sheet::Recheck::BeforeDelete, false)) {
            self.submit_delete_sheet(window, cx);
        }
    }

    /// Closes the sheet of read `generation`, if it is still the one shown, saying `notice`.
    fn end_delete_sheet(
        &self,
        generation: u64,
        notice: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.delete_sheet.read(cx);
        if !current.is_open() || current.generation() != generation {
            return;
        }
        self.close_delete_sheet(window, cx);
        if let Some(notice) = notice {
            window.push_notification(Notification::error(notice), cx);
        }
    }

    /// Cancel, or the end of the sheet: it closes and nothing else changes.
    pub(crate) fn close_delete_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_sheet.update(cx, |sheet, cx| {
            sheet.close();
            cx.notify();
        });
        self.library.update(cx, |library, cx| {
            library.close_sheet(Sheet::Delete, window, cx);
        });
    }

    /// Check again (or Try again): reads every plan again and shows them.
    pub(crate) fn check_delete_sheet_again(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.reread_delete_sheet(sheet::Recheck::Check, window, cx);
    }

    fn reread_delete_sheet(
        &self,
        recheck: sheet::Recheck,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.delete_sheet.read(cx).busy() {
            return;
        }
        let generation = self.delete_sheet.update(cx, |sheet, cx| {
            cx.notify();
            sheet.begin_recheck(recheck)
        });
        let members = (0..self.delete_sheet.read(cx).members().len()).collect();
        self.read_member_plans(generation, members, true, false, window, cx);
    }

    /// Delete in the sheet: a plan too old is read again first, and the sheet says so and
    /// waits for another press if anything changed; otherwise every member that can go is
    /// deleted.
    pub(crate) fn confirm_delete_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = self.delete_sheet.read(cx);
        if sheet.busy() || !matches!(sheet.action(), SheetAction::Delete { enabled: true, .. }) {
            return;
        }
        if sheet.stale(sheet::now_ms()) {
            self.reread_delete_sheet(sheet::Recheck::BeforeDelete, window, cx);
            return;
        }
        self.submit_delete_sheet(window, cx);
    }

    /// Deletes every member of the sheet that can go, with the plans it showed.
    fn submit_delete_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = self.delete_sheet.read(cx);
        let single = sheet.members().len() == 1;
        let queue = sheet
            .members()
            .iter()
            .zip(sheet.contexts())
            .filter_map(|(member, context)| {
                member.deletable_plan().map(|plan| {
                    // Pressing Delete sends each changed copy the sheet showed to the Trash.
                    let mut plan = plan.clone();
                    plan.confirm_changed_copies();
                    (context.clone(), member.name.clone(), plan)
                })
            })
            .collect::<Vec<_>>();
        self.close_delete_sheet(window, cx);
        if !single {
            self.delete_in_turn(queue, window, cx);
            return;
        }
        let Some((context, name, plan)) = queue.into_iter().next() else {
            return;
        };
        if !context.still_matches(self, cx) {
            window.push_notification(Notification::error(CHANGED_BEFORE_DELETION), cx);
            return;
        }
        if self
            .library_route
            .read(cx)
            .resource_mutation_pending(&context.resource_id)
        {
            window.push_notification(Notification::error(CHANGE_PENDING), cx);
            return;
        }
        self.confirm_resource_deletion(plan, name, &context, window, cx);
    }

    fn confirm_resource_deletion(
        &self,
        plan: ResourceDeletionPlan,
        resource_name: String,
        deletion_context: &ResourceDeletionContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expected_resource_id = plan.resource_id.clone();
        let submitted = self.submit_deletion(
            LibraryMutation::DeleteResource {
                plan: Box::new(plan),
            },
            deletion_context,
            window,
            cx,
            move |this, result, window, cx| {
                    this.end_selecting(cx);
                    cx.emit(ResourceRouteEvent::DeletionsEnded);
                    let failure = match result {
                        Ok(LibraryMutationUpdate::Completed {
                            read_model,
                            outcome:
                                MutationOutcome::ResourceDeleted {
                                    resource_id,
                                    native_artifact_count,
                                },
                            ..
                        }) if resource_id == expected_resource_id => {
                            LibraryRoute::mutate(&this.library_route, cx, |route| {
                                route.accept_status(read_model);
                            });
                            // The Library's page; its sources follow the delete in every
                            // window (a deleted member leaves its source's count, and the
                            // last one takes the source with it).
                            this.library.update(cx, |library, cx| {
                                library.request_library_resource_page(cx);
                            });
                            if deletion_removed_current_selection(
                                this.selected_id(cx),
                                &resource_id,
                            ) {
                                this.select(None, cx);
                                this.set_inspector_visible(false, cx);
                                this.clear_detail(cx);
                            }
                            window.push_notification(
                                Notification::success(format!(
                                    "Deleted {resource_name} and {native_artifact_count} native locations"
                                )),
                                cx,
                            );
                            return;
                        }
                        Ok(LibraryMutationUpdate::Completed { .. }) => {
                            "The Library returned an unexpected deletion result. Refresh and check the item."
                                .to_owned()
                        }
                        Ok(LibraryMutationUpdate::Error(error)) => {
                            user_operation_error("delete this item", &error)
                        }
                        Err(error) => user_operation_error("delete this item", &error),
                    };
                    // The row is back: the Library dropped the change, and the window shows the
                    // Library as published.
                    window.push_notification(Notification::error(failure), cx);
            },
        );
        if let Err(message) = submitted {
            window.push_notification(Notification::error(message), cx);
        }
    }
}

impl ResourceRoute {
    /// Remove copy on a plugin-provided Target (S4b), by the Target's position among the
    /// detail's plugin-provided Targets: asks, then removes Kitling's own copy there through
    /// the reviewed removal its receipt authorises. Nothing is removed when the copy changed,
    /// is shared with another copy, or is no longer provided by the plugin. The plugin line
    /// shows each step in place of its action; nothing is a toast.
    pub(crate) fn request_plugin_copy_removal(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((resource_id, target_id, harness, provided)) =
            self.selected_detail().and_then(|detail| {
                let target = detail
                    .targets
                    .iter()
                    .filter(|target| detail.plugin_providing(target.id.as_str()).is_some())
                    .nth(index)?;
                let provided = detail.plugin_providing(target.id.as_str())?;
                detail.removable_copy(target.id.as_str())?;
                Some((
                    detail.resource.id.clone(),
                    target.id.to_string(),
                    runtime::harness_catalog::display_name(target.harness),
                    provided.clone(),
                ))
            })
        else {
            return;
        };
        let removal = PluginCopyRemoval {
            resource_id,
            target_id,
            phase: PluginCopyPhase::Removing,
        };
        if self.copy_removal_running() {
            // One Remove copy runs at a time; its line keeps showing it.
            return;
        }
        let context = match self.deletion_context(cx) {
            Ok(context) => context,
            Err(reason) => {
                tracing::warn!(reason, "Remove copy could not start");
                self.refuse_plugin_copy_removal(
                    removal,
                    PluginCopyPhase::Failed(COPY_NOT_REMOVED),
                    window,
                    cx,
                );
                return;
            }
        };
        let detail = remove_copy_prompt_detail(harness, &provided);
        let prompt = window.prompt(
            PromptLevel::Warning,
            &format!("Remove Kitling’s copy from {harness}?"),
            Some(&detail),
            &[PromptButton::cancel("Cancel"), PromptButton::ok("Remove")],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            if matches!(prompt.await, Ok(1)) {
                let _ = view.update_in(cx, |this, window, cx| {
                    this.remove_plugin_copy(removal, &context, window, cx);
                });
            }
        })
        .detach();
    }

    /// Plans, re-checks against the latest detail, and submits the removal `removal` names.
    fn remove_plugin_copy(
        &mut self,
        removal: PluginCopyRemoval,
        context: &ResourceDeletionContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !context.still_matches(self, cx) {
            self.refuse_plugin_copy_removal(
                removal,
                PluginCopyPhase::Failed(COPY_CHANGED),
                window,
                cx,
            );
            return;
        }
        if self.copy_removal_running()
            || self
                .library_route
                .read(cx)
                .resource_mutation_pending(&removal.resource_id)
        {
            // Another change to this Resource started while the prompt was open.
            self.refuse_plugin_copy_removal(
                removal,
                PluginCopyPhase::Failed(COPY_NOT_REMOVED),
                window,
                cx,
            );
            return;
        }
        self.start_plugin_copy_removal(removal.clone(), cx);
        let requested = self.request_deletion_plan(context, window, cx, {
            let removal = removal.clone();
            let context = context.clone();
            move |this, reply, window, cx| {
                // A switch already ended this removal.
                if !context.session_matches(this, cx) {
                    return;
                }
                let plan = match reply {
                    Some(Ok(plan)) => plan,
                    // The Resource changed while it was planned (or is no longer selected).
                    None | Some(Err(PlanFailure::Changed)) => {
                        this.finish_plugin_copy_removal(
                            removal,
                            PluginCopyPhase::Failed(COPY_CHANGED),
                            window,
                            cx,
                        );
                        return;
                    }
                    Some(Err(PlanFailure::Failed(error))) => {
                        let _ = user_operation_error("plan removing this copy", &error);
                        this.finish_plugin_copy_removal(
                            removal,
                            PluginCopyPhase::Failed(COPY_NOT_REMOVED),
                            window,
                            cx,
                        );
                        return;
                    }
                };
                let Some(availability) = this
                    .selected_detail()
                    .and_then(|detail| detail.plugin_copy_removal(&plan, &removal.target_id))
                else {
                    this.finish_plugin_copy_removal(
                        removal,
                        PluginCopyPhase::Failed(COPY_CHANGED),
                        window,
                        cx,
                    );
                    return;
                };
                this.submit_plugin_copy_removal(availability, removal, &context, window, cx);
            }
        });
        if let Err(reason) = requested {
            tracing::warn!(reason, "Remove copy could not be planned");
            self.finish_plugin_copy_removal(
                removal,
                PluginCopyPhase::Failed(COPY_NOT_REMOVED),
                window,
                cx,
            );
        }
    }

    /// Submits the re-checked removal and shows how it ended on its line.
    fn submit_plugin_copy_removal(
        &mut self,
        availability: engine::insights::deletion::AvailabilityRemovalPlan,
        removal: PluginCopyRemoval,
        context: &ResourceDeletionContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let submitted = self.submit_deletion(
            LibraryMutation::RemoveAvailability {
                plan: Box::new(availability),
            },
            context,
            window,
            cx,
            {
                let removal = removal.clone();
                move |this, result, window, cx| {
                    let phase = match result {
                        Ok(LibraryMutationUpdate::Completed {
                            read_model,
                            outcome: MutationOutcome::AvailabilityRemoved { .. },
                            ..
                        }) => {
                            LibraryRoute::mutate(&this.library_route, cx, |route| {
                                route.accept_status(read_model);
                            });
                            PluginCopyPhase::Removed
                        }
                        Ok(LibraryMutationUpdate::Error(error)) => {
                            let _ = user_operation_error("remove this copy", &error);
                            PluginCopyPhase::Failed(COPY_NOT_REMOVED)
                        }
                        Ok(LibraryMutationUpdate::Completed { .. }) => {
                            PluginCopyPhase::Failed(COPY_NOT_REMOVED)
                        }
                        Err(error) => {
                            let _ = user_operation_error("remove this copy", &error);
                            PluginCopyPhase::Failed(COPY_NOT_REMOVED)
                        }
                    };
                    this.finish_plugin_copy_removal(removal, phase, window, cx);
                }
            },
        );
        if let Err(reason) = submitted {
            tracing::warn!(reason, "Remove copy could not be submitted");
            self.finish_plugin_copy_removal(
                removal,
                PluginCopyPhase::Failed(COPY_NOT_REMOVED),
                window,
                cx,
            );
        }
    }

    /// Shows `removal` running on its line. Once submitted, the Library holds the Resource as
    /// busy until the removal ends, so Delete waits for it as it waits for any change.
    pub(crate) fn start_plugin_copy_removal(
        &mut self,
        removal: PluginCopyRemoval,
        cx: &mut Context<Self>,
    ) {
        self.set_plugin_copy_removal(Some(removal), cx);
    }

    /// Whether a Remove copy is running: from the confirmation, while its plan is read, until
    /// it answers. The Library holds the Resource busy only from its submission.
    fn copy_removal_running(&self) -> bool {
        self.plugin_copy_removal()
            .is_some_and(|removal| removal.phase == PluginCopyPhase::Removing)
    }

    /// Drops the Remove copy's line on a Library switch, whose replies are dropped, so it does
    /// not stay on "Removing". A re-open changes nothing here: the reply still comes, and only
    /// it says how the removal ended.
    pub(crate) fn abandon_plugin_copy_removals(&mut self, cx: &mut Context<Self>) {
        if self.plugin_copy_removal().is_some() {
            self.set_plugin_copy_removal(None, cx);
        }
    }

    /// Ends a Remove copy [`Self::start_plugin_copy_removal`] started, then shows how it ended
    /// on its line.
    pub(crate) fn finish_plugin_copy_removal(
        &mut self,
        removal: PluginCopyRemoval,
        phase: PluginCopyPhase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_plugin_copy_phase(removal, phase, window, cx);
    }

    /// Shows why a Remove copy that never started was refused. It ends no removal, and a line
    /// whose removal is still running keeps showing it.
    fn refuse_plugin_copy_removal(
        &mut self,
        removal: PluginCopyRemoval,
        phase: PluginCopyPhase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .plugin_copy_removal()
            .is_some_and(|current| current.phase == PluginCopyPhase::Removing)
        {
            return;
        }
        self.show_plugin_copy_phase(removal, phase, window, cx);
    }

    /// Shows `phase` on the line of `removal`, and moves focus from the action that is gone to
    /// the line's reason (ⓘ), so it is never lost. Nothing changes once another Resource is
    /// selected: its line is gone.
    fn show_plugin_copy_phase(
        &mut self,
        removal: PluginCopyRemoval,
        phase: PluginCopyPhase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_id(cx) != Some(&removal.resource_id) {
            return;
        }
        self.set_plugin_copy_removal(Some(PluginCopyRemoval { phase, ..removal }), cx);
        if let Some(inspector) = &self.inspector_view {
            inspector
                .read(cx)
                .plugin_reason_focus()
                .clone()
                .focus(window, cx);
        }
    }
}

#[path = "resource_bulk_delete.rs"]
mod bulk;
#[path = "delete_sheet.rs"]
pub(crate) mod sheet;

#[cfg(test)]
#[path = "resource_delete_tests.rs"]
mod tests;
