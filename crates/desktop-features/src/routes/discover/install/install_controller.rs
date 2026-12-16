//! Drives the Install sheet (design spec S2) for a skill folder, and a command-line trust request
//!, which reopens it bound to what it asked for: an install, or the permission review of a
//! Resource's waiting files. Reads run off the foreground; the decision is submitted
//! through the write FIFO as the app, never optimistically. Every other install is one click
//! (`one_click_install.rs`).

use super::harness_plugins_controller::PluginQueue;
use super::install_sheet::{
    InstallPlace, InstallSheet, ReadToken, SheetConfirm, SheetSource, SheetSubject, TrustRequestRef,
};
use super::install_sheet_presenters::{
    archive_refusal_line, install_refusal, replaced_line, sheet_title, unread_title,
};
use super::install_sheet_view::{InstallSheetFooter, InstallSheetView};
use super::one_click_install::Replaced;
use crate::routes::discover::install::harness_plugins::HarnessPlugins;
use crate::routes::discover::sources::add_from_git::FILES_REFUSED;
use crate::routes::discover::sources::sources_state::SourcesState;
use crate::routes::library::library_route::LibraryRoute;
use crate::shell::library_link::LibraryLink;
use crate::shell::sheet_dialogs::LazySheet;
use crate::shell::sheet_dialogs::Sheet;
use desktop_app::catalog::ReadFailure;
use desktop_app::supervisor::{ApplicationSupervisor, SupervisorRequestError};
use domain::{
    content_proposal::{ContentProposal, ProposedChange},
    identifiers::{BundleDigest, ResourceId},
};
use engine::install_preview::InstallRefusal;
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{AppContext as _, Context, Focusable as _, Window};
use gpui::{Entity, Subscription};
use gpui_component::{WindowExt as _, notification::Notification};
use protocol::request::Request;
use runtime::outcomes::{LibraryMutationFailureKind, LibraryMutationUpdate};
use std::path::Path;

/// The mutation a confirmed sheet submits: exactly what it shows, into the scope its preview
/// was read for. Nothing is re-read here, so changing the sidebar's selection while the sheet is
/// open never moves the install.
fn confirm_mutation(confirm: SheetConfirm) -> LibraryMutation {
    match confirm {
        SheetConfirm::Install {
            path,
            reviewed,
            replace: Some(resource_id),
        } => LibraryMutation::ReplaceWithFolder {
            path,
            resource_id,
            reviewed: Box::new(reviewed),
        },
        SheetConfirm::Install {
            path,
            reviewed,
            replace: None,
        } => LibraryMutation::ImportFolder {
            path,
            project_id: reviewed.project_id.clone(),
            reviewed: Box::new(reviewed),
        },
        SheetConfirm::Approve {
            resource_id,
            approvals,
            request_id,
        } => LibraryMutation::ApproveFiles {
            resource_id,
            approvals,
            request_id,
        },
    }
}

const fn installed(outcome: &MutationOutcome) -> bool {
    matches!(
        outcome,
        MutationOutcome::Resource { .. } | MutationOutcome::ResourceCommitted { .. }
    )
}

fn archives_directory() -> Option<std::path::PathBuf> {
    runtime::preferences::support_directory()
        .map(|support| runtime::opened_archives::archives_directory(&support))
}

/// What a command-line trust request opens: the sheet's source and the request it is bound to.
/// `None` when the request cannot be read, including an install whose reviewed digest does not
/// parse: without it the sheet could not tell that the folder changed since the review, so the
/// request fails closed instead of applying its answers to whatever the folder holds now.
fn trust_request_opening(id: &str, request: &str) -> Option<(SheetSource, TrustRequestRef)> {
    match serde_json::from_str::<Request>(request).ok()? {
        Request::ResourceImport {
            path,
            review: Some(review),
        } => Some((
            SheetSource::Folder(path),
            TrustRequestRef {
                id: id.to_owned(),
                digest: Some(BundleDigest::try_new(review.digest).ok()?),
                allowed: review.allow,
                declined: review.deny,
                excluded_target_ids: review.skip_targets,
            },
        )),
        Request::ResourceFilesApprove { resource_id, files } => {
            let resource_id = ResourceId::try_new(resource_id).ok()?;
            Some((
                SheetSource::Resource(resource_id),
                TrustRequestRef {
                    id: id.to_owned(),
                    allowed: files,
                    ..TrustRequestRef::default()
                },
            ))
        }
        _ => None,
    }
}

/// Bringing things into the Library: the Install sheet (a folder, an archive, a command-line
/// trust request), one-click installs from git, a harness's plugins brought in one after
/// another, and a Project's team plugins on offer. It reads the open Library through its
/// [`LibraryLink`].
pub(crate) struct InstallFlow {
    pub(crate) link: LibraryLink,
    pub(crate) library_route: Entity<LibraryRoute>,
    pub(crate) sources: Entity<SourcesState>,
    pub(crate) install_sheet: LazySheet<InstallSheet>,
    pub(crate) harness_plugins: Entity<HarnessPlugins>,
    pub(crate) plugin_queue: Option<PluginQueue>,
    pub(crate) later_plugin_queues: std::collections::VecDeque<PluginQueue>,
    pub(crate) team_plugins_for: Option<(String, String)>,
    pub(crate) team_plugins: Vec<engine::marketplace::TeamPlugin>,
    pub(crate) dismissed_team_plugin_projects: std::collections::BTreeSet<String>,
    pub(crate) team_plugins_task: Option<gpui::Task<()>>,
    pub(crate) waiting_archive: Option<Subscription>,
    pub(crate) _subscriptions: Vec<Subscription>,
}

impl InstallFlow {
    pub(crate) fn new(
        link: LibraryLink,
        library_route: Entity<LibraryRoute>,
        sources: Entity<SourcesState>,
        cx: &mut Context<Self>,
    ) -> Self {
        // The selected Project's team plugins follow the Library route's selection.
        let team_plugins = cx.observe(&library_route, |this: &mut Self, _, cx| {
            this.refresh_project_team_plugins(cx);
        });
        Self {
            link,
            library_route,
            sources,
            install_sheet: LazySheet::default(),
            harness_plugins: cx.new(|_| HarnessPlugins::default()),
            plugin_queue: None,
            later_plugin_queues: std::collections::VecDeque::new(),
            team_plugins_for: None,
            team_plugins: Vec::new(),
            dismissed_team_plugin_projects: std::collections::BTreeSet::new(),
            team_plugins_task: None,
            waiting_archive: None,
            _subscriptions: vec![team_plugins],
        }
    }

    /// Ends what the old Library started when the window switches Library: the plugin queue,
    /// the Install sheet, and the team plugins on offer. It reads nothing through the link, so
    /// the session may call it while it updates.
    pub(crate) fn close_for_switch(&mut self, cx: &mut Context<Self>) {
        // The plugins chosen from the old Library's are not brought into the new one.
        self.end_plugin_queue();
        if let Some(sheet) = self.install_sheet.existing() {
            sheet.update(cx, InstallSheet::finished);
        }
        self.reset_project_team_plugins();
    }

    pub(crate) fn close_sheet(
        &self,
        sheet: crate::shell::sheet_dialogs::Sheet,
        cx: &mut gpui::App,
    ) {
        self.link.close_sheet(sheet, cx);
    }

    pub(crate) const fn library_route(&self) -> &Entity<LibraryRoute> {
        &self.library_route
    }

    pub(crate) fn open_install_sheet(
        &self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = SheetSource::Folder(path.to_string_lossy().into_owned());
        self.open_sheet(&source, None, window, cx);
    }

    pub(crate) fn open_archive_sheet(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A zip that launched the app arrives before its Library is open: it waits for it. The
        // first one waiting opens; the sheet shows one source at a time.
        if self.link.session().read(cx).subscription().is_none() {
            if self.waiting_archive.is_none() {
                let path = path.to_path_buf();
                let session = self.link.session().clone();
                self.waiting_archive =
                    Some(
                        cx.observe_in(&session, window, move |this, session, window, cx| {
                            if session.read(cx).subscription().is_some() {
                                this.waiting_archive = None;
                                this.open_archive_sheet(&path, window, cx);
                            }
                        }),
                    );
            }
            return;
        }
        let source = SheetSource::Archive {
            path: path.to_string_lossy().into_owned(),
        };
        self.open_sheet(&source, None, window, cx);
    }

    pub(crate) fn open_trust_request(
        &self,
        proposal: &ContentProposal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ProposedChange::Trust(trust) = &proposal.change else {
            return;
        };
        let Some((source, request)) = trust_request_opening(&proposal.id, &trust.request) else {
            tracing::warn!("a command-line trust request could not be read");
            return;
        };
        self.open_sheet(&source, Some(request), window, cx);
    }

    pub(crate) fn open_sheet(
        &self,
        source: &SheetSource,
        request: Option<TrustRequestRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .install_sheet
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())
        {
            return;
        }
        // Opened first: a sheet that cannot open leaves nothing loading behind it.
        if self.open_install_dialog(window, cx).is_err() {
            return;
        }
        let read = self.install_sheet.entity(cx).update(cx, |sheet, cx| {
            sheet.forget_place();
            sheet.begin_loading(source.clone(), request, cx)
        });
        self.read_sheet(source, &read, window, cx);
    }

    pub(crate) fn choose_install_place(
        &mut self,
        place: InstallPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.install_sheet.existing().cloned() else {
            return;
        };
        if sheet.read(cx).chosen_place() == Some(&place) {
            return;
        }
        sheet.update(cx, |sheet, _| sheet.choose_place(place));
        self.retry_install(window, cx);
    }

    pub(crate) fn retry_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.install_sheet.existing().cloned() else {
            return;
        };
        let Some(source) = sheet.read(cx).source() else {
            return;
        };
        let request = sheet.read(cx).request().cloned();
        let read = sheet.update(cx, |sheet, cx| {
            sheet.begin_loading(source.clone(), request, cx)
        });
        self.read_sheet(&source, &read, window, cx);
    }

    /// Where an install lands, read when the sheet reads its source: a command-line request goes
    /// where it was filed (requests carry no Project, so user scope); otherwise the place chosen
    /// in the sheet, else the Project whose page is shown, else every project. The preview
    /// names that place, and the install submits exactly it ([`confirm_mutation`]).
    pub(crate) fn install_project_id(&self, cx: &gpui::App) -> Option<String> {
        if let Some(sheet) = self.install_sheet.existing() {
            let sheet = sheet.read(cx);
            if sheet.request().is_some() {
                return None;
            }
            if let Some(place) = sheet.chosen_place() {
                return place.project_id().map(ToOwned::to_owned);
            }
        }
        self.library_route
            .read(cx)
            .model()
            .workspace_selection
            .project_id()
            .map(ToOwned::to_owned)
    }

    fn read_sheet(
        &self,
        source: &SheetSource,
        token: &ReadToken,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let token = token.clone();
        let Some(library) = self
            .link
            .session()
            .read(cx)
            .subscription()
            .map(|subscription| subscription.library_id().clone())
        else {
            self.refuse_read(&token, &SupervisorRequestError::NotOpen.to_string(), cx);
            return;
        };
        if let SheetSource::Archive { path } = source {
            self.open_archive(path, &token, window, cx);
            return;
        }
        let supervisor = cx.global::<ApplicationSupervisor>().handle();
        let project_id = self.install_project_id(cx);
        let read = match source {
            SheetSource::Archive { .. } => return,
            SheetSource::Folder(path) => {
                let read = supervisor.preview_install(&library, path.clone(), project_id, cx);
                cx.background_spawn(async move {
                    read.await
                        .map(|preview| {
                            preview
                                .map(|preview| SheetSubject::Install(Box::new(preview)))
                                .map_err(plain_refusal)
                        })
                        .map_err(|error| ReadFailure::Failed(error.to_string()))
                })
            }
            SheetSource::Resource(resource_id) => {
                let read = supervisor.read_approval_review(&library, resource_id.clone(), cx);
                cx.background_spawn(async move {
                    read.await
                        .map(|review| Ok(SheetSubject::Approve(Box::new(review))))
                        .map_err(|error| ReadFailure::Failed(error.to_string()))
                })
            }
        };
        let started = self.link.session().read(cx).begin_operation();
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            if let Err(error) = &result {
                tracing::warn!(%error, "could not read what the sheet shows");
            }
            let _ = this.update(cx, |this, cx| {
                // Another Library's sheet can be reading the same source.
                if !this.link.session().read(cx).same_library(started) {
                    return;
                }
                if let Some(sheet) = this.install_sheet.existing() {
                    sheet.update(cx, |sheet, cx| sheet.receive(&token, result, cx));
                }
            });
        })
        .detach();
    }

    fn open_archive(&self, path: &str, token: &ReadToken, window: &Window, cx: &mut Context<Self>) {
        let Some(directory) = archives_directory() else {
            self.refuse_read(token, "Kitling has no support folder", cx);
            return;
        };
        let archive = std::path::PathBuf::from(path);
        let unpack = cx.background_spawn(async move {
            runtime::opened_archives::open_archive(&directory, &archive)
        });
        let token = token.clone();
        let started = self.link.session().read(cx).begin_operation();
        cx.spawn_in(window, async move |this, cx| {
            let opened = unpack.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.link.session().read(cx).same_library(started) {
                    return;
                }
                match opened {
                    Ok(opened) => {
                        let folder = opened.folder().to_string_lossy().into_owned();
                        let held = this.install_sheet.existing().is_some_and(|sheet| {
                            sheet.update(cx, |sheet, _| sheet.hold_archive(&token, opened))
                        });
                        if held {
                            this.read_sheet(&SheetSource::Folder(folder), &token, window, cx);
                        }
                    }
                    Err(runtime::opened_archives::OpenArchiveError::Refused(refusal)) => {
                        tracing::info!(%refusal, "a zip was not opened");
                        let line = archive_refusal_line(&refusal);
                        if let Some(sheet) = this.install_sheet.existing() {
                            sheet.update(cx, |sheet, cx| {
                                sheet.receive(&token, Ok(Err(InstallRefusal::Refused(line))), cx);
                            });
                        }
                    }
                    Err(runtime::opened_archives::OpenArchiveError::Failed(error)) => {
                        tracing::warn!(%error, "a zip could not be opened");
                        this.refuse_read(&token, &error, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn refuse_read(&self, token: &ReadToken, reason: &str, cx: &mut Context<Self>) {
        if let Some(sheet) = self.install_sheet.existing() {
            sheet.update(cx, |sheet, cx| {
                sheet.receive(token, Err(ReadFailure::Failed(reason.to_owned())), cx);
            });
        }
    }

    fn open_install_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let controller = cx.entity();
        let sheet = self.install_sheet.entity(cx);
        let body =
            cx.new(|cx| InstallSheetView::new(sheet.clone(), controller.downgrade(), window, cx));
        let footer =
            cx.new(|cx| InstallSheetFooter::new(sheet.clone(), controller.downgrade(), cx));
        let focus = body.read(cx).focus_handle(cx);
        crate::shell::sheet_dialogs::open_sheet_dialog(
            self.link.sheet_dialogs(),
            Sheet::Install,
            move |cx| {
                use super::install_sheet::InstallPhase;
                match sheet.read(cx).phase() {
                    InstallPhase::Ready { subject, .. } | InstallPhase::Busy(subject) => {
                        sheet_title(Some(subject)).into()
                    }
                    InstallPhase::Loading(source)
                    | InstallPhase::Failed { source, .. }
                    | InstallPhase::Refused { source, .. } => unread_title(source).into(),
                    InstallPhase::Closed => sheet_title(None).into(),
                }
            },
            window,
            cx,
            move |spec, _, _| {
                let spec = spec
                    .body_view(body)
                    .footer_view(footer)
                    .initial_focus(move |_, _| Some(focus.clone()))
                    // A bare Return never grants: the primary takes a click, Space, or ⌘Return.
                    .on_ok(|_, _| false)
                    // Escape cancels, except while a decision is in flight.
                    .on_cancel(move |_, cx| {
                        controller.update(cx, |this, cx| this.cancel_install(cx))
                    });
                (spec, ())
            },
        )
    }

    /// Escape or Cancel: closes the sheet unless a decision is in flight. Returns whether the
    /// sheet closed.
    fn cancel_install(&self, cx: &mut Context<Self>) -> bool {
        self.close_install_sheet(cx);
        !self
            .install_sheet
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())
    }

    fn close_install_sheet(&self, cx: &mut Context<Self>) {
        if let Some(sheet) = self.install_sheet.existing().cloned() {
            sheet.update(cx, InstallSheet::close);
        }
    }

    pub(crate) fn dismiss_install(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.cancel_install(cx) {
            self.link.close_sheet(Sheet::Install, cx);
        }
    }

    pub(crate) fn decline_trust_request(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.install_sheet.existing().cloned() else {
            return;
        };
        let Some(id) = sheet.read(cx).request().map(|request| request.id.clone()) else {
            return;
        };
        sheet.update(cx, InstallSheet::finished);
        self.link.close_sheet(Sheet::Install, cx);
        self.link.dismiss_proposal(id, cx);
    }

    pub(crate) fn confirm_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.install_sheet.existing().cloned() else {
            return;
        };
        let Some(confirm) = sheet.update(cx, InstallSheet::begin_confirm) else {
            return;
        };
        let answers_request = match &confirm {
            SheetConfirm::Install { reviewed, .. } => reviewed.request_id.is_some(),
            SheetConfirm::Approve { request_id, .. } => request_id.is_some(),
        };
        // Replace yours names the skill it replaced, for its notification and Undo replace.
        let replacing = match &confirm {
            SheetConfirm::Install {
                replace: Some(_), ..
            } => sheet.read(cx).name_of_install(),
            _ => None,
        };
        let mutation = confirm_mutation(confirm);
        let operation = match self.link.session().read(cx).submit_mutation(mutation) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "could not submit a trust decision");
                sheet.update(cx, InstallSheet::confirm_failed);
                return;
            }
        };
        let handle = self.link.request_handle(cx);
        let (admission, receiver) = operation.into_parts();
        crate::shell::native_sheet::detach_in_host(window, cx, async move |this, cx| {
            let result = receiver.recv().await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The switch closed this decision's sheet. A sheet open now is the new Library's.
                if !this.link.session().read(cx).same_library(admission) {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome,
                        ..
                    }) if installed(&outcome) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_status(read_model);
                        });
                        if let Some(sheet) = this.install_sheet.existing() {
                            sheet.update(cx, InstallSheet::finished);
                        }
                        this.link.close_sheet(Sheet::Install, cx);
                        if let Some(replaced) = replaced_by(&outcome, replacing.as_deref()) {
                            Self::notify_replaced(replaced, window, cx);
                        }
                        if answers_request && let Some(handle) = &handle {
                            handle.proposals_changed();
                        }
                    }
                    // Refused for a reason no retry changes (an untrusted Project, a request's
                    // scope): the sheet says why, without Retry.
                    Ok(LibraryMutationUpdate::Error(error))
                        if install_refusal(&error.to_string()).is_some() =>
                    {
                        tracing::info!(%error, "the install was refused");
                        if let Some(line) = install_refusal(&error.to_string())
                            && let Some(sheet) = this.install_sheet.existing()
                        {
                            sheet.update(cx, |sheet, cx| sheet.confirm_refused(line, cx));
                        }
                    }
                    // The files changed since they were shown: show them again, and say so.
                    Ok(LibraryMutationUpdate::Error(error))
                        if error.kind() == LibraryMutationFailureKind::Conflict =>
                    {
                        tracing::info!(%error, "files changed while they were reviewed");
                        let reload = this.install_sheet.existing().and_then(|sheet| {
                            sheet.update(cx, InstallSheet::source_changed_since_review)
                        });
                        if let Some((source, read)) = reload {
                            this.read_sheet(&source, &read, window, cx);
                        }
                    }
                    other => {
                        if let Ok(LibraryMutationUpdate::Error(error)) = &other {
                            tracing::warn!(%error, "a trust decision changed nothing");
                        }
                        if let Some(sheet) = this.install_sheet.existing() {
                            sheet.update(cx, InstallSheet::confirm_failed);
                        }
                    }
                }
            });
        });
    }

    fn notify_replaced(replaced: Replaced, window: &mut Window, cx: &mut Context<Self>) {
        let notification = Notification::success(replaced_line(&replaced.name));
        let notification = Self::with_undo_replace(notification, vec![replaced], cx);
        crate::shell::native_sheet::push_host_notification(window, notification, cx);
    }

    pub(crate) fn include_target(
        &self,
        resource_id: ResourceId,
        target_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_target_choice(
            LibraryMutation::IncludeTarget {
                resource_id,
                target_id,
            },
            window,
            cx,
        );
    }

    pub(crate) fn submit_target_choice(
        &self,
        mutation: LibraryMutation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operation = match self
            .link
            .session()
            .read(cx)
            .submit_mutation(mutation.clone())
        {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "could not submit a delivery choice");
                window.push_notification(
                    Notification::error(crate::presenters::submission_error_message(error)),
                    cx,
                );
                return;
            }
        };
        let (_, receiver) = operation.into_parts();
        let route = self.library_route.clone();
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(LibraryMutationUpdate::Error(error)) = receiver.recv().await {
                tracing::warn!(%error, "a delivery choice changed nothing");
                let message = crate::routes::resources::resource_presenters::delivery_choice_failed(
                    &mutation, &error,
                );
                let _ = cx.update(|window, cx| {
                    crate::shell::problem_toast::show_delivery_error(message, &route, window, cx);
                });
            }
        })
        .detach();
    }
}

pub(crate) fn plain_refusal(refusal: InstallRefusal) -> InstallRefusal {
    match refusal {
        InstallRefusal::NothingToInstall => InstallRefusal::NothingToInstall,
        InstallRefusal::Refused(detail) => {
            tracing::info!(%detail, "the source's files were refused");
            InstallRefusal::Refused(FILES_REFUSED.to_owned())
        }
    }
}

fn replaced_by(outcome: &MutationOutcome, name: Option<&str>) -> Option<Replaced> {
    let (
        Some(name),
        MutationOutcome::ResourceCommitted {
            resource_id,
            head_revision_id,
            previous_revision_id,
            ..
        },
    ) = (name, outcome)
    else {
        return None;
    };
    Some(Replaced {
        resource_id: resource_id.clone(),
        name: name.to_owned(),
        before: previous_revision_id.as_deref().cloned(),
        installed: Some((**head_revision_id).clone()),
    })
}

#[cfg(test)]
#[path = "install_controller_tests.rs"]
mod tests;
