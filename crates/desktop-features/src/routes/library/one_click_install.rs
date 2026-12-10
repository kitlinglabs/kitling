//! One-click install: a Discover plugin, pick or repository, Add from Git, and
//! a team's plugins read the source, then install it to the default Targets (every active
//! harness, the scope the preview was read for), bound to the previewed commit and digest.
//!
//! Anything to decide is decided once, when adding: when members ask for permissions or a
//! member's name is taken by a different Resource, one dialog asks (let the tools run without
//! asking, off by default; Keep yours or Replace per name) before anything installs. Otherwise
//! the install happens at once with the default choices (`engine::one_click::InstallChoices`).
//! Either way every permission is answered, so nothing waits (scripts are delivered as they
//! are). A name answered Replace replaces the person's own: the same Resource follows the source
//! with the incoming files as its newest version, so no name clash is left to answer, and Undo
//! replace puts their version back.
//!
//! How an install ended ([`InstallEnd`]) goes to whoever started it. In the Library and Discover
//! one notification also says so; a refusal or a failed read says why, with Try again when
//! another try can succeed. Setup shows it on the source's own row instead ([`Ended::inline`]),
//! so nothing there points away from Setup.

use super::super::sheet_dialogs::Sheet;
use super::LibrarySessionController;
use super::installs::plain_refusal;
use crate::actions::ShowVersionHistory;
use crate::routes::library::add_from_git::{Recovery, source_error_line};
use crate::routes::library::git_sheet_preview::{PluginRef, SourceRequestRef};
use crate::routes::library::install_questions_presenters::{
    BatchAnswers, BatchQuestions, NOTHING_ADDED, add_subtitle,
};
use crate::routes::library::install_questions_view::{
    BatchInstallQuestionsView, InstallQuestionsFooter, ReviewSheet,
};
use crate::routes::library::install_sheet_presenters::{
    ALREADY_ADDED, INSTALL_FAILED, NEEDS_GIT, OFFLINE, SOURCE_CHANGED, TRY_AGAIN,
    copy_changed_line, install_refusal, refusal_line,
};
use crate::routes::library::library_changes::CHANGED_SINCE;
use crate::routes::library::library_route::LibraryRoute;
use desktop_app::catalog::{CatalogService, ReadFailure};
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::{FetchAuthority, FetchControls, GitService};
use domain::catalog::CatalogEntry;
use domain::identifiers::{ResourceId, RevisionId};
use domain::trust::visible_text;
use domain::upstream::{UpstreamPath, UpstreamPin, UpstreamSnapshot, UpstreamSourceKind};
use engine::install_preview::InstallRefusal;
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::one_click::{InstallChoices, NameAnswer, OneClickRefusal};
use engine::upstream::{MemberChoice, UpstreamInstallPreview, UpstreamMemberPreview};
use gpui::{App, AppContext as _, Context, Entity, Focusable as _, Window};
use gpui_component::{button::Button, notification::Notification};
use runtime::outcomes::{LibraryMutationFailureKind, LibraryMutationUpdate};
use runtime::sources::{GitPreview, SourceError, SourceErrorKind};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

pub(crate) type Retry =
    Rc<dyn Fn(&mut LibrarySessionController, &mut Window, &mut Context<LibrarySessionController>)>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InstallEnd {
    Installed {
        whole: bool,
        items: usize,
        replaced: Vec<Replaced>,
    },
    KeptYours,
    Cancelled,
    Failed(String),
}

impl InstallEnd {
    pub(crate) const fn installed(&self) -> Option<bool> {
        match self {
            Self::Installed { whole, .. } => Some(*whole),
            Self::KeptYours | Self::Cancelled | Self::Failed(_) => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Replaced {
    pub(crate) resource_id: ResourceId,
    /// Its name. Untrusted text.
    pub(crate) name: String,
    pub(crate) before: Option<RevisionId>,
    /// The version the install made, read inside it: Undo replace goes back only while this
    /// is still current, so it never overwrites a later change.
    pub(crate) installed: Option<RevisionId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Report {
    Notify,
    Inline,
}

pub(crate) struct Ended {
    report: Report,
    then: Then,
}

type Then = Box<
    dyn FnOnce(
        &mut LibrarySessionController,
        &InstallEnd,
        &mut Window,
        &mut Context<LibrarySessionController>,
    ),
>;

impl Ended {
    pub(crate) fn notify(
        then: impl FnOnce(
            &mut LibrarySessionController,
            &InstallEnd,
            &mut Window,
            &mut Context<LibrarySessionController>,
        ) + 'static,
    ) -> Self {
        Self {
            report: Report::Notify,
            then: Box::new(then),
        }
    }

    pub(crate) fn inline(
        then: impl FnOnce(
            &mut LibrarySessionController,
            &InstallEnd,
            &mut Window,
            &mut Context<LibrarySessionController>,
        ) + 'static,
    ) -> Self {
        Self {
            report: Report::Inline,
            then: Box::new(then),
        }
    }
}

pub(crate) fn nothing_after() -> Ended {
    Ended::notify(|_, _, _, _| {})
}

pub(crate) struct GitInstall {
    pub(crate) git: GitPreview,
    pub(crate) request: Option<SourceRequestRef>,
    pub(crate) plugin: Option<PluginRef>,
}

impl GitInstall {
    fn name(&self) -> String {
        if let Some(plugin) = &self.plugin {
            return plugin.plugin.to_string();
        }
        match self.git.preview.members.as_slice() {
            [member] => member.preview.as_ref().map_or_else(
                |_| self.git.kind.short_name(),
                |preview| preview.name.clone(),
            ),
            _ => self.git.kind.short_name(),
        }
    }

    pub(crate) fn read_install(&self) -> ReadInstall {
        ReadInstall {
            name: self.name(),
            kind: self.git.kind.clone(),
            snapshot: Arc::clone(&self.git.snapshot),
            preview: self.git.preview.clone(),
            request_id: self.request.as_ref().map(|request| request.id.clone()),
            finish: InstallKind {
                answers_request: self.request.is_some(),
                git: true,
                whole: self.git.not_imported.is_empty() && self.git.lossy.is_empty(),
            },
            left_out: BTreeSet::new(),
        }
    }
}

/// A source read for install, waiting only for the person's choices: what the notification
/// calls it, the commit and members it installs, how its install is finished, and the members
/// it leaves out because the person chose another plugin's of the same name in a batch.
pub(crate) struct ReadInstall {
    name: String,
    kind: UpstreamSourceKind,
    snapshot: Arc<UpstreamSnapshot>,
    preview: UpstreamInstallPreview,
    request_id: Option<String>,
    finish: InstallKind,
    left_out: BTreeSet<Option<UpstreamPath>>,
}

impl ReadInstall {
    fn pick(pick: desktop_app::catalog::PickPreview) -> Self {
        let kind = pick.entry.source_kind();
        let preview = UpstreamInstallPreview {
            kind: kind.clone(),
            pin: UpstreamPin {
                commit: pick.snapshot.commit.clone(),
                upstream_digest: pick.snapshot.upstream_digest.clone(),
            },
            members: vec![UpstreamMemberPreview {
                upstream_path: pick.upstream_path,
                preview: Ok(pick.preview),
            }],
            yours: Vec::new(),
        };
        Self {
            name: pick.entry.name,
            kind,
            snapshot: pick.snapshot,
            preview,
            request_id: None,
            finish: InstallKind::default(),
            left_out: BTreeSet::new(),
        }
    }

    pub(crate) const fn fetched(&self) -> bool {
        self.finish.git
    }

    pub(crate) fn leaving_out(self, left_out: BTreeSet<Option<UpstreamPath>>) -> Self {
        Self { left_out, ..self }
    }

    #[cfg(test)]
    pub(crate) fn questions(&self) -> engine::one_click::InstallQuestions {
        engine::one_click::install_questions(&self.preview)
    }

    fn subtitle(&self) -> String {
        let (source, plugins) = match &self.kind {
            UpstreamSourceKind::Git { url, .. } => (Some(url.short_name()), 0),
            UpstreamSourceKind::Marketplace { location, .. } => {
                (Some(location.url.short_name()), 1)
            }
            UpstreamSourceKind::KitlingCatalog { .. } => (None, 0),
        };
        let items = self
            .preview
            .members
            .iter()
            .filter(|member| member.preview.is_ok())
            .count();
        add_subtitle(source.as_deref(), plugins, items)
    }

    fn replaceable_names(&self) -> Vec<(ResourceId, String)> {
        self.preview
            .members
            .iter()
            .filter_map(|member| member.preview.as_ref().ok())
            .filter_map(|preview| {
                preview
                    .replaceable_id()
                    .map(|id| (id.clone(), preview.name.clone()))
            })
            .collect()
    }

    pub(crate) fn mutation(
        &self,
        choices: &InstallChoices,
    ) -> Result<(LibraryMutation, Vec<Replaced>), OneClickRefusal> {
        let mut members = engine::one_click::one_click_members(&self.preview, choices)?;
        for member in &mut members {
            if self.left_out.contains(&member.upstream_path) {
                member.choice = MemberChoice::Skip;
            }
        }
        if members
            .iter()
            .all(|member| member.choice == MemberChoice::Skip)
        {
            return Err(OneClickRefusal::NothingToAdd);
        }
        // Only the names the person answered Replace: one taken over without asking already
        // held the same content, so nothing of theirs changed and there is nothing to undo.
        let replaced = members
            .iter()
            .filter(|member| choices.names.get(&member.upstream_path) == Some(&NameAnswer::Replace))
            .filter_map(|member| match &member.choice {
                MemberChoice::Replace(resource_id) => Some(Replaced {
                    resource_id: resource_id.clone(),
                    name: self
                        .preview
                        .members
                        .iter()
                        .find(|previewed| previewed.upstream_path == member.upstream_path)
                        .and_then(|previewed| previewed.preview.as_ref().ok())
                        .map_or_default(|preview| preview.name.clone()),
                    before: None,
                    installed: None,
                }),
                _ => None,
            })
            .collect();
        let project_id = self
            .preview
            .members
            .iter()
            .find_map(|member| member.preview.as_ref().ok())
            .and_then(|preview| preview.project_id.clone());
        Ok((
            runtime::sources::install_from_upstream(
                &self.kind,
                &self.snapshot,
                members,
                self.request_id.clone(),
                project_id,
            ),
            replaced,
        ))
    }
}

pub(crate) struct UnreadPlugin {
    pub(crate) line: String,
    pub(crate) retryable: bool,
}

pub(crate) type PluginRead = Box<
    dyn FnOnce(
        &mut LibrarySessionController,
        Result<ReadInstall, UnreadPlugin>,
        &mut Window,
        &mut Context<LibrarySessionController>,
    ),
>;

pub(crate) type BatchAnswered = Box<
    dyn FnOnce(
        &mut LibrarySessionController,
        Option<Vec<(ReadInstall, InstallChoices)>>,
        &mut Window,
        &mut Context<LibrarySessionController>,
    ),
>;

type Asking = Rc<RefCell<Option<(Vec<ReadInstall>, BatchAnswered)>>>;

/// The window's install notifications. A successful install's notice uses the type alone, so a
/// newer one replaces the previous one instead of stacking; a failed install's notice is keyed
/// by the plugin's name.
pub(crate) struct InstallNoticeId;

impl LibrarySessionController {
    pub(crate) fn install_plugin(
        &mut self,
        plugin: PluginRef,
        retry: Option<Retry>,
        ended: Ended,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = plugin.plugin.to_string();
        self.read_plugin(
            plugin,
            Box::new(move |this, read, window, cx| match read {
                Ok(install) => this.install_read(install, retry, ended, window, cx),
                Err(unread) => {
                    let retry = retry.filter(|_| unread.retryable);
                    this.failed(&name, unread.line, retry, ended, window, cx);
                }
            }),
            window,
            cx,
        );
    }

    pub(crate) fn read_plugin(
        &mut self,
        plugin: PluginRef,
        then: PluginRead,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(library), Some(git)) = (self.library_id(), GitService::get(cx)) else {
            let unread = UnreadPlugin {
                line: NEEDS_GIT.to_owned(),
                retryable: true,
            };
            then(self, Err(unread), window, cx);
            return;
        };
        let project_id = self.install_project_id(cx);
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .preview_plugin(
                &library,
                git,
                Arc::clone(&plugin.marketplace),
                plugin.plugin.clone(),
                project_id,
                // Never the user's credentials for a marketplace discovery found.
                FetchControls::new(plugin.authority()),
                cx,
            );
        self.answer_plugin_read(plugin, read, then, window, cx);
    }

    /// Hands `then` the install `read` of `plugin` yields, or why it can't be installed.
    fn answer_plugin_read(
        &self,
        plugin: PluginRef,
        read: gpui::Task<Result<runtime::sources::GitPreview, runtime::sources::SourceError>>,
        then: PluginRead,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let name = plugin.plugin.to_string();
        let started = self.session.begin_operation();
        let address = plugin_address(&plugin);
        if let Some(task) =
            crate::shell::native_sheet::spawn_in_host(window, cx, async move |this, cx| {
                let result = read.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if !this.session.same_library(started) {
                        return;
                    }
                    let read = match upstream_read(result, &address, false, true) {
                        Ok(Ok(git)) => Ok(GitInstall {
                            git,
                            request: None,
                            plugin: Some(plugin),
                        }
                        .read_install()),
                        Ok(Err(refusal)) => {
                            this.collect_git_cache(cx);
                            Err(UnreadPlugin {
                                line: refusal_line(&refusal),
                                retryable: false,
                            })
                        }
                        Err(failure) => {
                            this.collect_git_cache(cx);
                            Err(UnreadPlugin {
                                line: failure_line(&name, &failure),
                                retryable: true,
                            })
                        }
                    };
                    then(this, read, window, cx);
                });
            })
        {
            task.detach();
        }
    }

    pub(crate) fn install_git_source(
        &self,
        source: domain::upstream::ProposedSource,
        request: Option<SourceRequestRef>,
        authority: FetchAuthority,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = source.url.short_name();
        let retry = git_retry(&source, request.as_ref(), authority);
        let (Some(library), Some(git)) = (self.library_id(), GitService::get(cx)) else {
            Self::install_failed(&name, NEEDS_GIT.to_owned(), Some(retry), window, cx);
            return;
        };
        // A request installs where it was filed (user scope).
        let project_id = request
            .is_none()
            .then(|| self.install_project_id(cx))
            .flatten();
        let read = cx.global::<ApplicationSupervisor>().handle().preview_git(
            &library,
            git,
            source.clone(),
            None,
            project_id,
            FetchControls::new(authority),
            cx,
        );
        let started = self.session.begin_operation();
        if let Some(task) =
            crate::shell::native_sheet::spawn_in_host(window, cx, async move |this, cx| {
                let result = read.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if !this.session.same_library(started) {
                        return;
                    }
                    match upstream_read(result, &source, request.is_some(), false) {
                        Ok(Ok(git)) => this.install_git(
                            &GitInstall {
                                git,
                                request,
                                plugin: None,
                            },
                            Some(retry),
                            nothing_after(),
                            window,
                            cx,
                        ),
                        Ok(Err(refusal)) => {
                            this.collect_git_cache(cx);
                            Self::install_failed(&name, refusal_line(&refusal), None, window, cx);
                        }
                        Err(failure) => {
                            this.collect_git_cache(cx);
                            let line = failure_line(&name, &failure);
                            Self::install_failed(&name, line, Some(retry), window, cx);
                        }
                    }
                });
            })
        {
            task.detach();
        }
    }

    pub(crate) fn install_git(
        &mut self,
        install: &GitInstall,
        retry: Option<Retry>,
        ended: Ended,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.install_read(install.read_install(), retry, ended, window, cx);
    }

    /// Installs `install` at once when it asks nothing; otherwise opens the one dialog that
    /// asks, and installs with its answers on Add (Cancel installs nothing).
    pub(crate) fn install_read(
        &mut self,
        install: ReadInstall,
        retry: Option<Retry>,
        ended: Ended,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fetched = install.fetched();
        self.review_installs(
            vec![install],
            Box::new(move |this, answered, window, cx| {
                if let Some((install, choices)) = answered.and_then(|mut answered| answered.pop()) {
                    this.install_with_choices(install, &choices, retry, ended, window, cx);
                } else {
                    if fetched {
                        this.collect_git_cache(cx);
                    }
                    (ended.then)(this, &InstallEnd::Cancelled, window, cx);
                }
            }),
            None,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_lines)] // Review flow + native sheet wiring kept in one function.
    pub(crate) fn review_installs(
        &mut self,
        installs: Vec<ReadInstall>,
        answered: BatchAnswered,
        reading: Option<Entity<ReviewSheet>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let questions = BatchQuestions::new(
            installs
                .iter()
                .map(|install| (install.name.clone(), install.subtitle(), &install.preview))
                .collect(),
        );
        if !questions.asks_anything() {
            if reading.is_some() {
                self.close_sheet(Sheet::InstallQuestions, window, cx);
            }
            let answers = BatchAnswers::new(&questions);
            answered(
                self,
                Some(with_answers(installs, &questions, &answers)),
                window,
                cx,
            );
            return;
        }
        let title: gpui::SharedString = questions.title().into();
        let pending: Asking = Rc::new(RefCell::new(Some((installs, answered))));
        let controller = cx.entity().downgrade();
        let add = {
            let pending = Rc::clone(&pending);
            let controller = controller.clone();
            let questions = questions.clone();
            Rc::new(
                move |answers: &BatchAnswers, window: &mut Window, cx: &mut gpui::App| {
                    let Some((installs, answered)) = pending.borrow_mut().take() else {
                        return;
                    };
                    let chosen = with_answers(installs, &questions, answers);
                    let _ =
                        crate::shell::native_sheet::with_host_window(window, cx, |window, cx| {
                            let _ = controller.update(cx, |this, cx| {
                                this.close_sheet(Sheet::InstallQuestions, window, cx);
                                answered(this, Some(chosen), window, cx);
                            });
                        });
                },
            )
        };
        let cancel = {
            let pending = Rc::clone(&pending);
            Rc::new(move |window: &mut Window, cx: &mut gpui::App| {
                let taken = pending.borrow_mut().take();
                let _ = crate::shell::native_sheet::with_host_window(window, cx, |window, cx| {
                    let _ = controller.update(cx, |this, cx| {
                        this.close_sheet(Sheet::InstallQuestions, window, cx);
                        if let Some((_, answered)) = taken {
                            answered(this, None, window, cx);
                        }
                    });
                });
            })
        };
        let body =
            cx.new(|cx| BatchInstallQuestionsView::new(questions, add.clone(), cancel.clone(), cx));
        let focus = body.read(cx).focus_handle(cx);
        if let Some(reading) = reading {
            reading.update(cx, |sheet, cx| sheet.ask(title.to_string(), body, cx));
            // The title is the sheet's own, drawn with the sheet window.
            if let Some(handle) = self
                .sheet_dialogs()
                .read(cx)
                .dialog(Sheet::InstallQuestions)
                .cloned()
            {
                let _ = handle.window_handle().update(cx, |_, sheet_window, cx| {
                    sheet_window.refresh();
                    focus.focus(sheet_window, cx);
                });
            } else {
                window.refresh();
                focus.focus(window, cx);
            }
            return;
        }
        let shown = body.clone();
        let footer = cx.new(|_| InstallQuestionsFooter::new(body.clone()));
        super::open_sheet_dialog(
            self.sheet_dialogs(),
            Sheet::InstallQuestions,
            window,
            cx,
            body,
            footer.into(),
            Some(focus),
            move |_| title.clone(),
            // Return adds, with the answers shown.
            move |window, cx| {
                let answers = shown.read(cx).answers().clone();
                add(&answers, window, cx);
                false
            },
            // Escape cancels: nothing installs.
            move |window, cx| {
                cancel(window, cx);
                false
            },
        );
    }

    pub(crate) fn install_with_choices(
        &mut self,
        install: ReadInstall,
        choices: &InstallChoices,
        retry: Option<Retry>,
        ended: Ended,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mutation, replaced) = match install.mutation(choices) {
            Ok(submission) => submission,
            Err(refusal) => {
                if install.finish.git {
                    self.collect_git_cache(cx);
                }
                match refusal {
                    OneClickRefusal::NothingToAdd => {
                        if ended.report == Report::Notify {
                            crate::shell::native_sheet::push_host_notification(
                                window,
                                Notification::info(NOTHING_ADDED).id::<InstallNoticeId>(),
                                cx,
                            );
                        }
                        (ended.then)(self, &InstallEnd::KeptYours, window, cx);
                    }
                    OneClickRefusal::Member(refusal) => {
                        let line = refusal_line(&plain_refusal(refusal));
                        self.failed(&install.name, line, None, ended, window, cx);
                    }
                }
                return;
            }
        };
        self.submit_install(
            mutation,
            Submitted {
                names: install.replaceable_names(),
                name: install.name,
                kind: install.finish,
                replaced,
            },
            retry,
            ended,
            window,
            cx,
        );
    }

    pub(crate) fn install_pick(
        &mut self,
        entry: CatalogEntry,
        retry: Option<Retry>,
        ended: Ended,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = entry.name.clone();
        let (Some(library), Some(service)) = (self.library_id(), CatalogService::get(cx)) else {
            let line = format!("Couldn't read {}", visible_text(&name));
            self.failed(&name, line, retry, ended, window, cx);
            return;
        };
        let project_id = self.install_project_id(cx);
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .preview_pick(&library, service, entry, project_id, cx);
        let started = self.session.begin_operation();
        if let Some(task) =
            crate::shell::native_sheet::spawn_in_host(window, cx, async move |this, cx| {
                let result = read.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if !this.session.same_library(started) {
                        return;
                    }
                    match result {
                        Ok(Ok(pick)) => {
                            this.install_read(ReadInstall::pick(pick), retry, ended, window, cx);
                        }
                        Ok(Err(refusal)) => {
                            let line = refusal_line(&plain_refusal(refusal));
                            this.failed(&name, line, None, ended, window, cx);
                        }
                        Err(failure) => {
                            let line = failure_line(&name, &failure);
                            this.failed(&name, line, retry, ended, window, cx);
                        }
                    }
                });
            })
        {
            task.detach();
        }
    }

    /// Submits one install through the write FIFO as the app, never optimistically, and ends it
    /// as `ended` says.
    fn submit_install(
        &mut self,
        mutation: LibraryMutation,
        submitted: Submitted,
        retry: Option<Retry>,
        ended: Ended,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Submitted {
            name,
            kind,
            replaced,
            names,
        } = submitted;
        let operation = match self.session.submit_mutation(mutation) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "could not submit an install");
                self.failed(&name, INSTALL_FAILED.to_owned(), retry, ended, window, cx);
                return;
            }
        };
        let handle = self.request_handle();
        let (admission, receiver) = operation.into_parts();
        if let Some(task) =
            crate::shell::native_sheet::spawn_in_host(window, cx, async move |this, cx| {
                let result = receiver.recv().await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if !this.session.same_library(admission) {
                        return;
                    }
                    if kind.git {
                        // Records the new URL as this Library's at once, or lets an unused fetch go.
                        this.collect_git_cache(cx);
                    }
                    let failure = match result {
                        Ok(LibraryMutationUpdate::Completed {
                            read_model,
                            outcome,
                            ..
                        }) => {
                            LibraryRoute::mutate(&this.library_route, cx, |route| {
                                route.accept_status(read_model);
                            });
                            if kind.answers_request
                                && let Some(handle) = &handle
                            {
                                handle.proposals_changed();
                            }
                            let items = match &outcome {
                                MutationOutcome::UpstreamCommitted { resource_ids, .. } => {
                                    resource_ids.len()
                                }
                                MutationOutcome::Resource { .. } => 1,
                                _ => 0,
                            };
                            let end = InstallEnd::Installed {
                                whole: kind.whole,
                                items,
                                replaced: with_versions(replaced, &outcome),
                            };
                            if ended.report == Report::Notify {
                                Self::notify_installed(&name, &end, window, cx);
                            }
                            (ended.then)(this, &end, window, cx);
                            return;
                        }
                        // The Library already has this source: nothing changed.
                        Ok(LibraryMutationUpdate::Error(error))
                            if error.already_added().is_some() =>
                        {
                            tracing::info!(%error, "the source is already added");
                            (ALREADY_ADDED.to_owned(), None)
                        }
                        // Refused for a reason no retry changes (an untrusted Project, a request's
                        // scope).
                        Ok(LibraryMutationUpdate::Error(error))
                            if install_refusal(&error.to_string()).is_some() =>
                        {
                            tracing::info!(%error, "the install was refused");
                            (
                                install_refusal(&error.to_string())
                                    .unwrap_or(INSTALL_FAILED)
                                    .to_owned(),
                                None,
                            )
                        }
                        // The files changed since they were read, or a replaced skill's copy in a
                        // harness changed while it moved: another try reads them again.
                        Ok(LibraryMutationUpdate::Error(error))
                            if error.kind() == LibraryMutationFailureKind::Conflict =>
                        {
                            tracing::info!(%error, "the source changed while it was installed");
                            let line = copy_changed_line(&error.to_string(), &names)
                                .unwrap_or_else(|| SOURCE_CHANGED.to_owned());
                            (line, retry)
                        }
                        other => {
                            if let Ok(LibraryMutationUpdate::Error(error)) = &other {
                                tracing::warn!(%error, "an install changed nothing");
                            }
                            (INSTALL_FAILED.to_owned(), retry)
                        }
                    };
                    let (line, retry) = failure;
                    this.failed(&name, line, retry, ended, window, cx);
                });
            })
        {
            task.detach();
        }
    }

    fn notify_installed(name: &str, end: &InstallEnd, window: &mut Window, cx: &mut Context<Self>) {
        let InstallEnd::Installed { replaced, .. } = end else {
            return;
        };
        let message = added_notice(name, replaced);
        let notification = if replaced.is_empty() {
            Notification::success(message)
        } else {
            Self::with_undo_replace(Notification::success(message), replaced.clone(), cx)
        };
        crate::shell::native_sheet::push_host_notification(
            window,
            notification.id::<InstallNoticeId>(),
            cx,
        );
    }

    pub(crate) fn with_undo_replace(
        notification: Notification,
        replaced: Vec<Replaced>,
        cx: &Context<Self>,
    ) -> Notification {
        let controller = cx.entity().downgrade();
        notification.action(move |_, _, _| {
            let controller = controller.clone();
            let replaced = replaced.clone();
            Button::new("install-undo-replace")
                .label(UNDO_REPLACE)
                .on_click(move |_, window, cx| {
                    if let Some(controller) = controller.upgrade() {
                        controller.update(cx, |this, cx| {
                            this.undo_replace(
                                replaced.clone(),
                                Box::new(|_, result, window, cx| {
                                    if let Err(refused) = result {
                                        say_undo_refused(refused, window, cx);
                                    }
                                }),
                                window,
                                cx,
                            );
                        });
                    }
                })
        })
    }

    pub(crate) fn undo_replace(
        &mut self,
        replaced: Vec<Replaced>,
        done: UndoDone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let restores = replaced
            .into_iter()
            .map(|skill| match (skill.before, skill.installed) {
                (Some(before), Some(installed)) => Some(LibraryMutation::RestoreRevision {
                    resource_id: skill.resource_id,
                    revision_id: before,
                    expected_head_revision_id: installed,
                }),
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        let Some(restores) = restores else {
            tracing::warn!("a replaced skill has no version to go back to");
            done(self, Err(UndoRefused::Failed), window, cx);
            return;
        };
        self.submit_restores(restores, done, window, cx);
    }

    fn submit_restores(
        &mut self,
        mut restores: Vec<LibraryMutation>,
        done: UndoDone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(restore) = restores.pop() else {
            done(self, Ok(()), window, cx);
            return;
        };
        let resource_id = match &restore {
            LibraryMutation::RestoreRevision { resource_id, .. } => Some(resource_id.clone()),
            _ => None,
        };
        let operation = match self.session.submit_mutation(restore) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "could not submit an undo of a replace");
                done(self, Err(UndoRefused::Failed), window, cx);
                return;
            }
        };
        let (admission, receiver) = operation.into_parts();
        if let Some(task) =
            crate::shell::native_sheet::spawn_in_host(window, cx, async move |this, cx| {
                let result = receiver.recv().await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if !this.session.same_library(admission) {
                        return;
                    }
                    match result {
                        Ok(LibraryMutationUpdate::Completed { read_model, .. }) => {
                            LibraryRoute::mutate(&this.library_route, cx, |route| {
                                route.accept_status(read_model);
                            });
                            this.submit_restores(restores, done, window, cx);
                        }
                        other => {
                            let refused = match (&other, resource_id) {
                                (Ok(LibraryMutationUpdate::Error(error)), Some(resource_id))
                                    if error.kind() == LibraryMutationFailureKind::Conflict =>
                                {
                                    UndoRefused::ChangedSince(resource_id)
                                }
                                _ => UndoRefused::Failed,
                            };
                            if let Ok(LibraryMutationUpdate::Error(error)) = &other {
                                tracing::warn!(%error, "an undo of a replace changed nothing");
                            }
                            done(this, Err(refused), window, cx);
                        }
                    }
                });
            })
        {
            task.detach();
        }
    }

    fn failed(
        &mut self,
        name: &str,
        line: String,
        retry: Option<Retry>,
        ended: Ended,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ended.report == Report::Notify {
            Self::install_failed(name, line.clone(), retry, window, cx);
        }
        (ended.then)(self, &InstallEnd::Failed(line), window, cx);
    }

    fn install_failed(
        name: &str,
        line: String,
        retry: Option<Retry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut notification = Notification::warning(line);
        if let Some(retry) = retry {
            let controller = cx.entity().downgrade();
            notification = notification.action(move |_, _, _| {
                let controller = controller.clone();
                let retry = Rc::clone(&retry);
                Button::new("install-try-again")
                    .label(TRY_AGAIN)
                    .on_click(move |_, window, cx| {
                        if let Some(controller) = controller.upgrade() {
                            controller.update(cx, |this, cx| retry(this, window, cx));
                        }
                    })
            });
        }
        crate::shell::native_sheet::push_host_notification(
            window,
            notification.id1::<InstallNoticeId>(gpui::SharedString::from(name.to_owned())),
            cx,
        );
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UndoRefused {
    Failed,
    ChangedSince(ResourceId),
}

impl UndoRefused {
    pub(crate) const fn line(&self) -> &'static str {
        match self {
            Self::Failed => UNDO_FAILED,
            Self::ChangedSince(_) => CHANGED_SINCE,
        }
    }
}

pub(crate) fn say_undo_refused(refused: UndoRefused, window: &mut Window, cx: &mut App) {
    crate::shell::native_sheet::push_host_notification(
        window,
        Notification::warning(refused.line()),
        cx,
    );
    if let UndoRefused::ChangedSince(resource_id) = refused {
        window.dispatch_action(Box::new(ShowVersionHistory(resource_id)), cx);
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum UndoReplace {
    #[default]
    Offered,
    Undoing,
    Done,
    Failed,
}

impl UndoReplace {
    pub(crate) const fn pending(self) -> bool {
        matches!(self, Self::Offered | Self::Failed)
    }

    pub(crate) const fn after(result: &Result<(), UndoRefused>) -> Self {
        if result.is_ok() {
            Self::Done
        } else {
            Self::Failed
        }
    }
}

fn yours(replaced: &[Replaced]) -> String {
    match replaced {
        [one] => format!("your {}", visible_text(&one.name)),
        [first, second] => format!(
            "your {} and {}",
            visible_text(&first.name),
            visible_text(&second.name)
        ),
        many => format!("your {} skills", many.len()),
    }
}

pub(crate) fn undo_words(replaced: &[Replaced], undo: UndoReplace) -> Option<String> {
    match undo {
        UndoReplace::Offered => None,
        UndoReplace::Undoing => Some(format!("Putting {} back…", yours(replaced))),
        UndoReplace::Done => {
            let are = if replaced.len() == 1 { "is" } else { "are" };
            Some(format!("{} {are} back", yours(replaced)))
        }
        UndoReplace::Failed => Some(UNDO_FAILED.to_owned()),
    }
}

fn with_versions(mut replaced: Vec<Replaced>, outcome: &MutationOutcome) -> Vec<Replaced> {
    if let MutationOutcome::UpstreamCommitted {
        replaced: revisions,
        ..
    } = outcome
    {
        for skill in &mut replaced {
            if let Some(revision) = revisions
                .iter()
                .find(|revision| revision.resource_id == skill.resource_id)
            {
                skill.before = Some(revision.previous_revision_id.clone());
                skill.installed = Some(revision.revision_id.clone());
            }
        }
    }
    replaced
}

pub(crate) type UndoDone = Box<
    dyn FnOnce(
        &mut LibrarySessionController,
        Result<(), UndoRefused>,
        &mut Window,
        &mut Context<LibrarySessionController>,
    ),
>;

pub(crate) const UNDO_REPLACE: &str = "Undo replace";
pub(crate) const UNDO_FAILED: &str = "Couldn't undo the replace.";

pub(crate) fn added_notice(name: &str, replaced: &[Replaced]) -> String {
    let added = format!("Added {}", visible_text(name));
    match replaced_words(replaced) {
        Some(words) => format!("{added} · {words}"),
        None => added,
    }
}

pub(crate) fn replaced_words(replaced: &[Replaced]) -> Option<String> {
    let name = |skill: &Replaced| visible_text(&skill.name);
    match replaced {
        [] => None,
        [one] => Some(format!("{} replaced", name(one))),
        [first, second] => Some(format!("{} and {} replaced", name(first), name(second))),
        many => Some(format!("{} skills replaced", many.len())),
    }
}

struct Submitted {
    name: String,
    kind: InstallKind,
    replaced: Vec<Replaced>,
    names: Vec<(ResourceId, String)>,
}

#[derive(Clone, Copy, Default)]
struct InstallKind {
    answers_request: bool,
    git: bool,
    whole: bool,
}

pub(crate) fn git_retry(
    source: &domain::upstream::ProposedSource,
    request: Option<&SourceRequestRef>,
    authority: FetchAuthority,
) -> Retry {
    let source = source.clone();
    let request = request.cloned();
    Rc::new(move |this, window, cx| {
        this.install_git_source(source.clone(), request.clone(), authority, window, cx);
    })
}

fn with_answers(
    installs: Vec<ReadInstall>,
    questions: &BatchQuestions,
    answers: &BatchAnswers,
) -> Vec<(ReadInstall, InstallChoices)> {
    installs
        .into_iter()
        .zip(answers.choices(questions))
        .map(|(install, (choices, left_out))| (install.leaving_out(left_out), choices))
        .collect()
}

fn failure_line(name: &str, failure: &ReadFailure) -> String {
    match failure {
        ReadFailure::Offline => OFFLINE.to_owned(),
        ReadFailure::NeedsGit => NEEDS_GIT.to_owned(),
        ReadFailure::Failed(line) if !line.is_empty() => visible_text(line),
        ReadFailure::Failed(_) => format!("Couldn't read {}", visible_text(name)),
    }
}

pub(crate) fn plugin_address(plugin: &PluginRef) -> domain::upstream::ProposedSource {
    let marketplace = &plugin.marketplace;
    marketplace
        .catalog
        .plugin(&plugin.plugin)
        .and_then(|entry| {
            engine::marketplace::plugin_location(
                &marketplace.source,
                &marketplace.commit,
                &entry.source,
            )
            .ok()
        })
        .filter(|location| {
            !location.url.is_private_address()
                || location.url.host() == marketplace.source.url.host()
        })
        .unwrap_or_else(|| marketplace.source.clone())
}

/// What a read of a git source or plugin at `address` gives an install: the preview, a
/// failure another try may change (offline, git missing, a line in plain words), or a refusal
/// in plain words (nothing to install, or why the source cannot be installed), never git's or
/// the engine's own text. A proposed source (`proposed`) that cannot be reached names its host.
pub(crate) fn upstream_read(
    result: Result<GitPreview, SourceError>,
    address: &domain::upstream::ProposedSource,
    proposed: bool,
    plugin: bool,
) -> Result<Result<GitPreview, InstallRefusal>, ReadFailure> {
    let error = match result {
        Ok(preview) => return Ok(Ok(preview)),
        Err(error) => error,
    };
    match error.kind() {
        SourceErrorKind::Offline => Err(ReadFailure::Offline),
        SourceErrorKind::NothingToAdd => Ok(Err(InstallRefusal::NothingToInstall)),
        SourceErrorKind::MissingGit => Err(ReadFailure::NeedsGit),
        kind => match source_error_line(address, &error, proposed) {
            (line, Some(Recovery::Retry)) => Err(ReadFailure::Failed(line)),
            (line, _) if !plugin && !cannot_succeed(kind) => Err(ReadFailure::Failed(line)),
            (line, _) => Ok(Err(InstallRefusal::Refused(line))),
        },
    }
}

const fn cannot_succeed(kind: SourceErrorKind) -> bool {
    matches!(
        kind,
        SourceErrorKind::BundleRefused | SourceErrorKind::DigestMismatch
    )
}

#[cfg(test)]
#[path = "one_click_install_tests.rs"]
pub(crate) mod tests;
