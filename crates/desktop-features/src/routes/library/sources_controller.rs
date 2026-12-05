//! Drives git sources and update checks for the window: the sources list (Settings → Sources,
//! the Resource page's source line, Discover's "✓ Added"), Check Sources for Updates, Update,
//! Pause and Remove on a source, Stop updates on one member, Show source,
//! the Add from Git sheet (with its fetch progress), and Change source folder. Reads and
//! fetches run off the foreground through the supervisor; nothing runs when a Library opens.

use super::LibrarySessionController;
use crate::routes::library::add_from_git::{
    ADD_TITLE, AddFromGitSheet, Begun, FetchToken, ProposedRequest, REQUEST_TITLE, host,
};
use crate::routes::library::add_from_git_view::{AddFromGitFooter, AddFromGitView};
use crate::routes::library::git_sheet_preview::{Discovered, SourceRequestRef};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::sheet_dialogs::Sheet;
use crate::routes::library::source_folder::{SourceFolderSheet, SourceTarget};
use crate::routes::library::source_folder_view::{SourceFolderFooter, SourceFolderView};
use crate::routes::library::source_presenters::{CHANGE_SOURCE_FOLDER, STOP_UPDATES, list_name};
use crate::routes::library::sources_state::{SourceActionFailure, SourcesState};
use crate::routes::resources::resource_route::delete::SourceMemberTarget;
use crate::routes::settings::sources_settings::{
    REMOVE, RemovableMember, STOP_MEMBER_DETAIL, delete_members_label, keep_members_label,
    remove_detail, remove_members_detail, remove_title, stop_member_title,
};
use desktop_app::library_queries::LibraryQueryKey;
use desktop_app::query_state::{QueryLoadState, QuerySnapshot};
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::{FetchAuthority, FetchControls, GitService, SourceAccess};
use domain::identifiers::{ResourceId, UpstreamSourceId};
use domain::upstream::{ProposedSource, UpstreamSourceKind};
use engine::contexts::ContextMutation;
use engine::ids::LibraryId;
use engine::mutations::LibraryMutation;
use engine::upstream::{LibrarySkill, UpstreamSourceStatus};
use gpui::{App, AppContext as _, Context, Entity, Focusable as _, Window};
use runtime::outcomes::LibraryMutationUpdate;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// How long work runs before its busy label or spinner shows (design spec States).
pub(crate) const SPINNER_DELAY: Duration = Duration::from_millis(300);
/// How often a running fetch's bytes so far are read for its progress bar.
const PROGRESS_POLL: Duration = Duration::from_millis(250);

impl LibrarySessionController {
    /// The window's sources.
    pub(crate) const fn sources(&self) -> &Entity<SourcesState> {
        &self.sources
    }

    pub(crate) fn library_id(&self) -> Option<LibraryId> {
        self.session
            .subscription()
            .map(|subscription| subscription.library_id().clone())
    }

    /// Shows the sources of `library`, attached now: what the Library's query store holds, read
    /// first if it holds nothing. The store reads them again whenever anyone changes them (this
    /// or another window, the `kitling` command, an agent, an update check), and the window
    /// shows each read as its query key arrives ([`Self::show_sources`]). Its eval runs are
    /// followed with them, for an update that waits on its check.
    pub(super) fn watch_sources(&self, library: &LibraryId, cx: &mut Context<Self>) {
        self.sources.update(cx, SourcesState::reset);
        if let Some(handle) = self.request_handle() {
            let runs = desktop_app::eval_runs::EvalRuns::for_library(&handle, cx);
            self.sources
                .update(cx, |sources, cx| sources.follow_eval_runs(runs, cx));
        }
        let supervisor = cx.global::<ApplicationSupervisor>().handle();
        supervisor.request_sources(library, cx);
        supervisor.request_library_skills(library, cx);
        self.show_sources(cx);
        self.show_library_skills(cx);
    }

    /// Retry on "Couldn't read sources": reads the sources again.
    pub(crate) fn retry_sources(&self, cx: &mut Context<Self>) {
        if let Some(library) = self.library_id() {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .request_sources(&library, cx);
            self.show_sources(cx);
        }
    }

    /// Shows the sources the Library's query store holds, and asks for them again when they went
    /// stale. A failed read keeps the list shown.
    pub(super) fn show_sources(&self, cx: &mut Context<Self>) {
        let Some((library, snapshot)) =
            self.query_snapshot::<Vec<UpstreamSourceStatus>>(&LibraryQueryKey::Sources)
        else {
            return;
        };
        if snapshot.state == QueryLoadState::Stale {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .request_sources(&library, cx);
        }
        self.sources
            .update(cx, |sources, cx| sources.show(snapshot, cx));
    }

    /// Shows the Library's Skills the query store holds, for Discover's "In your Library", as
    /// [`Self::show_sources`] shows the sources.
    pub(super) fn show_library_skills(&self, cx: &mut Context<Self>) {
        let Some((library, snapshot)) =
            self.query_snapshot::<Vec<LibrarySkill>>(&LibraryQueryKey::LibrarySkills)
        else {
            return;
        };
        if snapshot.state == QueryLoadState::Stale {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .request_library_skills(&library, cx);
        }
        if let Some(error) = &snapshot.error {
            tracing::warn!(%error, "could not read the Library's skills");
        }
        if let Some(skills) = snapshot.data {
            self.sources
                .update(cx, |sources, cx| sources.show_skills(skills, cx));
        }
    }

    /// The query store's `T` for `key` in the attached Library, with that Library.
    pub(super) fn query_snapshot<T: desktop_app::library_queries::CachedQuery>(
        &self,
        key: &LibraryQueryKey,
    ) -> Option<(LibraryId, QuerySnapshot<Arc<T>>)> {
        let library = self.library_id()?;
        let snapshot = self.request_handle()?.snapshot::<T>(key)?;
        Some((library, snapshot))
    }

    /// Check Sources for Updates (⌥⌘R) for `None` (paused sources skipped), or Check now, Try
    /// again, and Check for updates on one source. An update found applies with Update
    /// automatically on, else waits for Update. After 300 ms the check shows: "Checking" on
    /// its rows and, for every source, "Checking Sources" in the File menu.
    pub(crate) fn check_sources(&self, only: Option<UpstreamSourceId>, cx: &mut Context<Self>) {
        let Some(library) = self.library_id() else {
            return;
        };
        let Some(run) = self
            .sources
            .update(cx, |sources, cx| sources.begin_check(only.as_ref(), cx))
        else {
            return;
        };
        let check = cx.global::<ApplicationSupervisor>().handle().check_sources(
            &library,
            SourceAccess::of_app(self.data_root.clone(), cx),
            only.clone(),
            desktop_app::preference_writer::update_automatically(cx),
            cx,
        );
        // The run names this check to its timer and its answer: a check that ended, or that a
        // switch to another Library forgot, neither shows nor lands.
        let sources = self.sources.clone();
        let reveal = only.clone();
        let delay = cx.background_executor().timer(SPINNER_DELAY);
        // Whether this check began showing in the File menu, which it then leaves once.
        let menu_shown = std::rc::Rc::new(std::cell::Cell::new(false));
        let shown = menu_shown.clone();
        cx.spawn(async move |_, cx| {
            delay.await;
            sources.update(cx, |sources, cx| {
                if sources.reveal_check(run, reveal.as_ref(), cx) && reveal.is_none() {
                    shown.set(true);
                    crate::shell::app_menu::source_check_started(cx);
                }
            });
        })
        .detach();
        let sources = self.sources.clone();
        cx.spawn(async move |_, cx| {
            let result = check.await.map_err(|error| error.to_string());
            sources.update(cx, |sources, cx| {
                sources.finish_check(run, only.as_ref(), result, cx);
                if menu_shown.get() {
                    crate::shell::app_menu::source_check_finished(cx);
                }
            });
        })
        .detach();
    }

    /// Collects the git cache after a preview that installed nothing, or records a new git
    /// source's URL as this Library's.
    pub(crate) fn collect_git_cache(&self, cx: &Context<Self>) {
        if let (Some(library), Some(git)) = (self.library_id(), GitService::get(cx)) {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .collect_git_cache(&library, git, cx);
        }
    }

    /// Asks before Stop updates on one member from its Resource page, and stops it: the
    /// confirmation names the member, since the rest of the source keeps updating.
    pub(crate) fn confirm_stop_updates(
        &self,
        source_id: &UpstreamSourceId,
        member: ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(status) = self.sources.read(cx).status(source_id).cloned() else {
            return;
        };
        let Some(name) = status
            .members
            .iter()
            .find(|candidate| candidate.resource_id == member)
            .map(|member| member.name.clone())
        else {
            return;
        };
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            &stop_member_title(&name),
            Some(STOP_MEMBER_DETAIL),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok(STOP_UPDATES),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if matches!(confirmation.await, Ok(1)) {
                let _ = this.update(cx, |this, cx| {
                    this.submit_source_change(
                        status.source.id.clone(),
                        LibraryMutation::StopUpstreamUpdates {
                            resource_id: member,
                        },
                        SourceActionFailure::StopUpdates,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// Remove (Settings → Sources, S8b, or a member's More actions): asks first, naming each
    /// member the source brought, with two outcomes. Keep them, stop updates removes the source
    /// alone (its Resources stay, without updates). Delete N everywhere hands the members to
    /// `delete`, which opens the Delete sheet on them; the source goes with its last member.
    /// A source with no member to delete asks the old Remove question.
    pub(crate) fn confirm_remove_source(
        &self,
        source_id: &UpstreamSourceId,
        delete: impl FnOnce(Vec<SourceMemberTarget>, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(status) = self.sources.read(cx).status(source_id).cloned() else {
            return;
        };
        let members = status
            .members
            .iter()
            .filter_map(|member| {
                Some(SourceMemberTarget {
                    resource_id: member.resource_id.clone(),
                    name: member.name.clone(),
                    kind: member.kind?,
                })
            })
            .collect::<Vec<_>>();
        let title = remove_title(&list_name(&status.source.kind));
        let (detail, delete_label) = if members.is_empty() {
            (
                remove_detail(status.members.iter().filter_map(|member| member.kind)),
                None,
            )
        } else {
            let removable = status
                .members
                .iter()
                .filter_map(|member| {
                    Some(RemovableMember {
                        name: member.name.clone(),
                        kind: member.kind?,
                        edited: member.locally_modified == Some(true),
                    })
                })
                .collect::<Vec<_>>();
            (
                remove_members_detail(&removable),
                Some(delete_members_label(members.len())),
            )
        };
        let keep_label = if members.is_empty() {
            REMOVE
        } else {
            keep_members_label(members.len())
        };
        let mut buttons = vec![
            gpui::PromptButton::cancel("Cancel"),
            gpui::PromptButton::ok(keep_label),
        ];
        if let Some(label) = &delete_label {
            buttons.push(gpui::PromptButton::new(label.clone()));
        }
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            &title,
            Some(&detail),
            &buttons,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| match confirmation.await {
            Ok(1) => {
                let _ = this.update(cx, |this, cx| {
                    this.submit_source_change(
                        status.source.id.clone(),
                        LibraryMutation::RemoveUpstreamSource {
                            source_id: status.source.id.clone(),
                        },
                        SourceActionFailure::Remove,
                        cx,
                    );
                });
            }
            // Outside this controller's update: the Delete sheet reads the Library.
            Ok(2) => {
                let _ = cx.update(|window, cx| delete(members, window, cx));
            }
            _ => {}
        })
        .detach();
    }

    /// Submits a change to a source; a failure shows inline on its row.
    fn submit_source_change(
        &self,
        source_id: UpstreamSourceId,
        mutation: LibraryMutation,
        failure: SourceActionFailure,
        cx: &Context<Self>,
    ) {
        let receiver = match self.session.submit_mutation(mutation) {
            Ok(operation) => Some(operation.into_parts().1),
            Err(error) => {
                tracing::warn!(?error, "could not change a source");
                None
            }
        };
        cx.spawn(async move |this, cx| {
            let completed = match receiver {
                Some(receiver) => matches!(
                    receiver.recv().await,
                    Ok(LibraryMutationUpdate::Completed { .. })
                ),
                None => false,
            };
            let _ = this.update(cx, |this, cx| {
                this.sources.update(cx, |sources, cx| {
                    sources.action_ended(source_id, (!completed).then_some(failure), cx);
                });
            });
        })
        .detach();
    }

    /// See changes on a waiting update: what the update waiting for `resource_id` would change
    /// in its current version `head`, read off the foreground. `None` when the Library is not
    /// open or `resource_id` follows no source.
    pub(crate) fn read_waiting_update_changes(
        &self,
        resource_id: &ResourceId,
        head: domain::identifiers::RevisionId,
        cx: &App,
    ) -> Option<
        gpui::Task<
            Result<
                Option<engine::revision_changes::RevisionChanges>,
                desktop_app::supervisor::SupervisorRequestError,
            >,
        >,
    > {
        let library = self.library_id()?;
        let source_id = self
            .sources
            .read(cx)
            .for_resource(resource_id)?
            .source
            .id
            .clone();
        Some(
            cx.global::<ApplicationSupervisor>()
                .handle()
                .read_waiting_update_changes(
                    &library,
                    SourceAccess::of_app(self.data_root.clone(), cx),
                    source_id,
                    resource_id.clone(),
                    head,
                    cx,
                ),
        )
    }

    /// Update on a source's waiting update (the Resource page's source line). The update is
    /// read and answered off the foreground (every flagged row from the update, no permission
    /// granted), then its resolve is submitted through the write FIFO as the app. A member the
    /// user edited or paused keeps its copy; the update then waits on that member.
    pub(crate) fn update_source(&self, source_id: &UpstreamSourceId, cx: &mut Context<Self>) {
        let Some(library) = self.library_id() else {
            return;
        };
        if !self
            .sources
            .update(cx, |sources, cx| sources.begin_update(source_id, cx))
        {
            return;
        }
        let prepare = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .prepare_source_update(
                &library,
                SourceAccess::of_app(self.data_root.clone(), cx),
                source_id.clone(),
                cx,
            );
        let source_id = source_id.clone();
        cx.spawn(async move |this, cx| {
            let prepared = prepare.await;
            let submitted = this.update(cx, |this, cx| match prepared {
                Ok(Some(runtime::sources::UpdateApply::Ready { mutation, .. })) => {
                    match this.session.submit_mutation(*mutation) {
                        Ok(operation) => Some(operation.into_parts()),
                        Err(error) => {
                            tracing::warn!(?error, "could not submit an update");
                            this.finish_update(source_id.clone(), true, cx);
                            None
                        }
                    }
                }
                Ok(_) => {
                    this.finish_update(source_id.clone(), false, cx);
                    None
                }
                Err(error) => {
                    tracing::warn!(%error, "could not read an update");
                    this.finish_update(source_id.clone(), true, cx);
                    None
                }
            });
            let Ok(Some((admission, receiver))) = submitted else {
                return;
            };
            let result = receiver.recv().await;
            let _ = this.update(cx, |this, cx| {
                if !this.session.same_library(admission) {
                    return;
                }
                let failed = match result {
                    Ok(LibraryMutationUpdate::Completed { read_model, .. }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_status(read_model);
                        });
                        false
                    }
                    Ok(LibraryMutationUpdate::Error(error)) => {
                        tracing::warn!(%error, "an update changed nothing");
                        true
                    }
                    Err(_) => true,
                };
                this.finish_update(source_id, failed, cx);
            });
        })
        .detach();
    }

    /// Ends Update on `source_id`; the source line follows once the sources are read again.
    fn finish_update(&self, source_id: UpstreamSourceId, failed: bool, cx: &mut Context<Self>) {
        self.sources.update(cx, |sources, cx| {
            sources.update_ended(source_id, failed, cx);
        });
    }

    /// Pause updates or Resume updates on one source (S8a): machine-local, like its check row.
    /// A paused source is never checked automatically.
    pub(crate) fn set_source_paused(
        &self,
        source_id: UpstreamSourceId,
        paused: bool,
        cx: &Context<Self>,
    ) {
        let Some(library) = self.library_id() else {
            return;
        };
        let write = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .record_update_check(
                &library,
                source_id.clone(),
                engine::upstream::UpdateCheckWrite::Paused { paused },
                cx,
            );
        let failure = if paused {
            SourceActionFailure::Pause
        } else {
            SourceActionFailure::Resume
        };
        cx.spawn(async move |this, cx| {
            let result = write.await;
            if let Err(error) = &result {
                tracing::warn!(%error, "could not pause or resume a source");
            }
            let _ = this.update(cx, |this, cx| {
                this.sources.update(cx, |sources, cx| {
                    sources.action_ended(source_id, result.is_err().then_some(failure), cx);
                });
            });
        })
        .detach();
    }

    /// Show source (Resource page, More actions): opens the repository's web page, built from
    /// the validated host and owner/repository (always `https://`), never the stored string.
    pub(crate) fn show_source(&self, source_id: &UpstreamSourceId, cx: &Context<Self>) {
        let Some(status) = self.sources.read(cx).status(source_id) else {
            return;
        };
        match &status.source.kind {
            UpstreamSourceKind::Git { url, .. } => cx.open_url(&url.web_page()),
            UpstreamSourceKind::Marketplace { location, .. } => {
                cx.open_url(&location.url.web_page());
            }
            UpstreamSourceKind::KitlingCatalog { .. } => {}
        }
    }

    /// Open marketplace, the one recovery of a plugin its catalog moved: reads the catalog
    /// again and opens Discover scoped to it, where the plugin is installed again in one click.
    /// The button shows busy while the catalog is read, and a second press starts
    /// nothing; a catalog that cannot be read says so where Open marketplace was pressed. A read
    /// that lands after the window switched Library is dropped.
    pub(crate) fn open_source_marketplace(
        &self,
        source_id: &UpstreamSourceId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(UpstreamSourceKind::Marketplace { catalog, .. }) = self
            .sources
            .read(cx)
            .status(source_id)
            .map(|status| status.source.kind.clone())
        else {
            return;
        };
        let source_id = source_id.clone();
        if !self.sources.update(cx, |sources, cx| {
            sources.begin_open_marketplace(&source_id, cx)
        }) {
            return;
        }
        let Some(git) = GitService::get(cx) else {
            self.sources.update(cx, |sources, cx| {
                sources.marketplace_open_ended(source_id, true, cx);
            });
            return;
        };
        let started = self.session.begin_operation();
        let read = Self::read_marketplace(git, catalog, FetchAuthority::User, Arc::default(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Read for a Library the window has left: its scope and failure belong nowhere.
                if this.session.same_library(started) {
                    this.finish_open_marketplace(source_id, result, window, cx);
                }
            });
        })
        .detach();
    }

    /// Open marketplace's read landed for the window's Library: Discover opens scoped to it,
    /// or the failure shows where it was pressed.
    fn finish_open_marketplace(
        &self,
        source_id: UpstreamSourceId,
        result: Result<runtime::sources::Marketplace, runtime::sources::SourceError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(marketplace) => {
                self.sources.update(cx, |sources, cx| {
                    sources.marketplace_open_ended(source_id, false, cx);
                });
                self.show_marketplace(marketplace, Vec::new(), window, cx);
            }
            Err(error) => {
                tracing::warn!(%error, "could not read a moved plugin's marketplace");
                self.sources.update(cx, |sources, cx| {
                    sources.marketplace_open_ended(source_id, true, cx);
                });
            }
        }
    }

    /// Reads the marketplace catalog at `source` as the app, with `authority`, off the foreground.
    pub(crate) fn read_marketplace(
        git: Arc<runtime::git::sources::GitSources>,
        source: ProposedSource,
        authority: FetchAuthority,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        cx: &App,
    ) -> gpui::Task<Result<runtime::sources::Marketplace, runtime::sources::SourceError>> {
        cx.background_spawn(async move {
            runtime::sources::read_marketplace(&git, &source, authority.caller(&cancel))
        })
    }

    /// Opens Discover scoped to `marketplace`, with the `flags` of the result it came from;
    /// focus moves to its plugins.
    pub(crate) fn show_marketplace(
        &self,
        marketplace: runtime::sources::Marketplace,
        flags: Vec<engine::marketplace::CatalogFlag>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.discover_picks.update(cx, |picks, cx| {
            picks.show_marketplace(Arc::new(marketplace), flags, cx);
        });
        window.dispatch_action(Box::new(crate::actions::RevealDiscover), cx);
    }

    /// Install tools after "Needs git": asks macOS to install the command line tools, which
    /// include git. Runs only when the user presses it, and never in a sandboxed process.
    pub(crate) fn install_command_line_tools(cx: &App) {
        let setup = desktop_app::host::Host::get(cx).agent_setup;
        cx.background_spawn(async move { setup.install_command_line_tools() })
            .detach();
    }

    // -----------------------------------------------------------------------------------------
    // Add from Git
    // -----------------------------------------------------------------------------------------

    /// Opens Add from Git (File menu, ⌥⌘I).
    pub(crate) fn open_add_from_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_add_sheet(None, window, cx);
    }

    /// Opens Add from Git with a Discover result's repository filled in, for the user to choose
    /// a branch or folder (the recovery of a result that could not be installed as a whole).
    /// The result's flags show, and it is fetched anonymously, while the URL still names that
    /// repository. Nothing happens while another sheet is open.
    pub(crate) fn open_add_from_git_at(
        &mut self,
        install: &crate::routes::discover::discover_view::RepositoryInstall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet_open(cx) {
            return;
        }
        self.open_add_sheet(None, window, cx);
        self.add_from_git.update(cx, |sheet, cx| {
            sheet.set_discovered(
                install.source.clone(),
                Discovered {
                    flags: install.flags.clone(),
                },
                cx,
            );
        });
        if let Some(view) = self.add_from_git_view.clone() {
            view.update(cx, |view, cx| {
                view.set_url(install.source.url.as_str(), window, cx);
            });
        }
    }

    /// Whether one of the session's sheets is open (one sheet at a time).
    pub(crate) fn sheet_open(&self, cx: &App) -> bool {
        self.sheet_dialogs().read(cx).any_open()
    }

    /// Opens the sheet for a source an agent or the command line proposed (S6a).
    pub(crate) fn open_proposed_source(
        &mut self,
        request: SourceRequestRef,
        source: ProposedSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let proposed_host = host(&source);
        let new_host = !self.sources.read(cx).statuses().iter().any(|status| {
            matches!(&status.source.kind, UpstreamSourceKind::Git { url, .. }
                if url.identity().split('/').next() == Some(proposed_host.as_str()))
        });
        self.open_add_sheet(
            Some(ProposedRequest {
                request,
                source,
                new_host,
            }),
            window,
            cx,
        );
    }

    fn open_add_sheet(
        &mut self,
        request: Option<ProposedRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet_open(cx) {
            return;
        }
        self.add_from_git
            .update(cx, |sheet, cx| sheet.open(request, cx));
        let controller = cx.entity();
        let sheet = self.add_from_git.clone();
        let body =
            cx.new(|cx| AddFromGitView::new(sheet.clone(), controller.downgrade(), window, cx));
        let footer = cx.new(|cx| AddFromGitFooter::new(sheet.clone(), controller.downgrade(), cx));
        let focus = body.read(cx).focus_handle(cx);
        self.add_from_git_view = Some(body.clone());
        let submit = controller.clone();
        let titled = sheet.clone();
        super::open_sheet_dialog(
            self.sheet_dialogs(),
            Sheet::AddFromGit,
            window,
            cx,
            body,
            footer.into(),
            // A proposed source made editable by a recovery becomes plain Add from git.
            move |cx| {
                if titled.read(cx).request().is_some() {
                    REQUEST_TITLE.into()
                } else {
                    ADD_TITLE.into()
                }
            },
            // Continue only fetches, so Return may press it.
            move |window, cx| {
                submit.update(cx, |this, cx| this.continue_add_from_git(window, cx));
                false
            },
            // Escape cancels, a fetch in flight included.
            move |_, cx| {
                controller.update(cx, |this, cx| {
                    this.add_from_git.update(cx, AddFromGitSheet::close);
                    this.add_from_git_view = None;
                });
                true
            },
        );
        focus.focus(window, cx);
    }

    /// Continue: validates, fetches, and installs the files in one click.
    #[allow(clippy::too_many_lines)] // One fetch, its progress, and each way it can end.
    pub(crate) fn continue_add_from_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.add_from_git_view.clone() else {
            return;
        };
        let (url, reference, path) = view.read(cx).fields(cx);
        let Some(Begun {
            source,
            skill,
            token,
        }) = self
            .add_from_git
            .update(cx, |sheet, cx| sheet.begin(&url, &reference, &path, cx))
        else {
            return;
        };
        let (Some(library), Some(git)) = (self.library_id(), GitService::get(cx)) else {
            self.add_from_git.update(cx, |sheet, cx| {
                sheet.failed(&token, &runtime::sources::SourceError::Unsupported, cx);
            });
            return;
        };
        let request = self
            .add_from_git
            .read(cx)
            .request()
            .map(|proposed| proposed.request.clone());
        // A Discover result's repository, still named: its flags go on, and it stays anonymous.
        let discovered = self
            .add_from_git
            .read(cx)
            .discovered_at(source.url.as_str())
            .cloned();
        let authority = FetchAuthority::of_discovered(discovered.is_some());
        let progress = Arc::new(AtomicU64::new(0));
        let marketplace_source = source.clone();
        let marketplace_git = Arc::clone(&git);
        // A request installs where it was filed (user scope); the preview names that scope.
        let project_id = request
            .is_none()
            .then(|| self.install_project_id(cx))
            .flatten();
        let read = cx.global::<ApplicationSupervisor>().handle().preview_git(
            &library,
            git,
            source,
            skill,
            project_id,
            FetchControls::new(authority)
                .cancelled_by(token.flag())
                .reporting_to(Arc::clone(&progress)),
            cx,
        );
        let spinner = self.add_from_git.clone();
        let delay = cx.background_executor().timer(SPINNER_DELAY);
        let progress_token = token.clone();
        cx.spawn(async move |_, cx| {
            delay.await;
            spinner.update(cx, |sheet, cx| sheet.show_spinner(&progress_token, cx));
            // The bytes so far, while this is the sheet's fetch.
            loop {
                let received = progress.load(Ordering::Relaxed);
                if !spinner.update(cx, |sheet, cx| {
                    sheet.set_received(&progress_token, received, cx)
                }) {
                    return;
                }
                cx.background_executor().timer(PROGRESS_POLL).await;
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.add_from_git.read(cx).is_current(&token) {
                    // Cancelled while the files came (Escape, or a switch to another Library):
                    // the sheet open now, if any, is getting other files, and this fetch goes.
                    this.collect_git_cache(cx);
                    return;
                }
                let failed = match result {
                    Ok(preview) => match engine::one_click::installable(&preview.preview) {
                        Ok(()) => {
                            this.add_from_git
                                .update(cx, |sheet, cx| sheet.finished(&token, cx));
                            this.add_from_git_view = None;
                            this.close_sheet(Sheet::AddFromGit, window, cx);
                            // Tried again, `owner/repo@skill` reads the folder it resolved to.
                            let retry = super::one_click::git_retry(
                                &preview
                                    .kind
                                    .proposed()
                                    .unwrap_or_else(|| marketplace_source.clone()),
                                request.as_ref(),
                                authority,
                            );
                            this.install_git(
                                &super::one_click::GitInstall {
                                    git: preview,
                                    request,
                                    plugin: None,
                                },
                                Some(retry),
                                super::one_click::nothing_after(),
                                window,
                                cx,
                            );
                            return;
                        }
                        Err(refusal) => runtime::sources::SourceError::Library(
                            domain::trust::remote_text(&refusal.to_string()),
                        ),
                    },
                    // A marketplace: read its catalog and browse it in Discover.
                    Err(runtime::sources::SourceError::Marketplace) => {
                        Self::open_marketplace(
                            marketplace_git,
                            marketplace_source,
                            discovered,
                            token,
                            window,
                            cx,
                        );
                        return;
                    }
                    Err(error) => error,
                };
                this.add_from_git
                    .update(cx, |sheet, cx| sheet.failed(&token, &failed, cx));
                this.collect_git_cache(cx);
            });
        })
        .detach();
    }

    /// Reads the marketplace catalog Add from Git found and opens Discover scoped to it (read
    /// anonymously, its result's flags in the header, when a Discover result filled it in);
    /// the sheet keeps getting files until then, and a failure shows under the field.
    fn open_marketplace(
        git: Arc<runtime::git::sources::GitSources>,
        source: ProposedSource,
        discovered: Option<Discovered>,
        token: FetchToken,
        window: &Window,
        cx: &Context<Self>,
    ) {
        let authority = FetchAuthority::of_discovered(discovered.is_some());
        let flags = discovered.map_or_default(|discovered| discovered.flags);
        let read = Self::read_marketplace(git, source, authority, token.flag(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.add_from_git.read(cx).is_current(&token) {
                    this.collect_git_cache(cx);
                    return;
                }
                match result {
                    Ok(marketplace) => {
                        this.add_from_git
                            .update(cx, |sheet, cx| sheet.finished(&token, cx));
                        this.add_from_git_view = None;
                        this.close_sheet(Sheet::AddFromGit, window, cx);
                        // Discover takes focus on its first plugin once it shows.
                        this.show_marketplace(marketplace, flags, window, cx);
                    }
                    Err(error) => {
                        this.add_from_git
                            .update(cx, |sheet, cx| sheet.failed(&token, &error, cx));
                        this.collect_git_cache(cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Cancel: stops a fetch and closes the sheet; a proposed source keeps waiting.
    pub(crate) fn cancel_add_from_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_from_git.update(cx, AddFromGitSheet::close);
        self.add_from_git_view = None;
        self.close_sheet(Sheet::AddFromGit, window, cx);
    }

    /// Decline on a proposed source: removes the proposal; nothing is fetched or added.
    pub(crate) fn decline_add_from_git_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self
            .add_from_git
            .read(cx)
            .request()
            .map(|proposed| proposed.request.id.clone())
        else {
            return;
        };
        self.add_from_git.update(cx, AddFromGitSheet::close);
        self.add_from_git_view = None;
        self.close_sheet(Sheet::AddFromGit, window, cx);
        self.dismiss_proposal(id, cx);
    }

    /// Removes a proposal or command-line request without running anything, and wakes the
    /// windows that list them.
    pub(crate) fn dismiss_proposal(&self, id: String, cx: &Context<Self>) {
        let Some(handle) = self.request_handle() else {
            return;
        };
        let Some(receiver) = handle.mutate_context(ContextMutation::DismissProposal { id }) else {
            return;
        };
        cx.spawn(async move |_, _| {
            if let Err(error) = receiver.recv().await {
                tracing::warn!(%error, "could not decline a request");
            }
            handle.proposals_changed();
        })
        .detach();
    }

    // -----------------------------------------------------------------------------------------
    // Change source folder
    // -----------------------------------------------------------------------------------------

    /// Opens Change source folder (S4c) for `target`.
    pub(crate) fn open_change_source_folder(
        &self,
        target: SourceTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet_open(cx) {
            return;
        }
        self.source_folder
            .update(cx, |sheet, cx| sheet.open(target, cx));
        self.list_source_folders(cx);
        let controller = cx.entity();
        let sheet = self.source_folder.clone();
        let body =
            cx.new(|cx| SourceFolderView::new(sheet.clone(), controller.downgrade(), window, cx));
        let footer =
            cx.new(|cx| SourceFolderFooter::new(sheet.clone(), controller.downgrade(), cx));
        let focus = body.read(cx).focus_handle(cx);
        super::open_sheet_dialog(
            self.sheet_dialogs(),
            Sheet::SourceFolder,
            window,
            cx,
            body,
            footer.into(),
            |_| CHANGE_SOURCE_FOLDER.into(),
            move |window, cx| {
                controller.update(cx, |this, cx| this.use_source_folder(window, cx));
                false
            },
            move |_, cx| {
                sheet.update(cx, SourceFolderSheet::close);
                true
            },
        );
        focus.focus(window, cx);
    }

    /// Reads the folders the source could move to, for the read the sheet waits for. Without a
    /// Library or the app's git the read fails at once, so the sheet offers Try again.
    pub(crate) fn list_source_folders(&self, cx: &mut Context<Self>) {
        let Some((request, source_id)) = self
            .source_folder
            .read(cx)
            .loading()
            .map(|(request, target)| (request, target.source_id.clone()))
        else {
            return;
        };
        let sheet = self.source_folder.clone();
        let (Some(library), Some(git)) = (self.library_id(), GitService::get(cx)) else {
            sheet.update(cx, |sheet, cx| {
                sheet.receive(request, Err("the folders cannot be listed".into()), cx);
            });
            return;
        };
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .list_source_folders(&library, git, source_id, cx);
        cx.spawn(async move |_, cx| {
            let result = read.await.map_err(|error| error.to_string());
            sheet.update(cx, |sheet, cx| sheet.receive(request, result, cx));
        })
        .detach();
    }

    /// Retry after the folders could not be listed.
    pub(crate) fn retry_source_folders(&self, cx: &mut Context<Self>) {
        self.source_folder.update(cx, SourceFolderSheet::retry);
        self.list_source_folders(cx);
    }

    /// Use folder: moves the source to the chosen folder and takes its files as an update
    /// Kitling applies (nothing approved; an edited member keeps its copy). A move that changes
    /// nothing says "Couldn't change the folder" on the source's line.
    pub(crate) fn use_source_folder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.source_folder.read(cx).chosen_target() else {
            return;
        };
        self.source_folder.update(cx, SourceFolderSheet::close);
        self.close_sheet(Sheet::SourceFolder, window, cx);
        let source_id = target.source_id.clone();
        let failed = move |this: &Self, cx: &mut Context<Self>| {
            this.sources.update(cx, |sources, cx| {
                sources.action_ended(
                    source_id.clone(),
                    Some(SourceActionFailure::ChangeFolder),
                    cx,
                );
            });
        };
        let (Some(library), Some(git)) = (self.library_id(), GitService::get(cx)) else {
            failed(self, cx);
            return;
        };
        let folder = target.folder.and_then(|folder| folder.0);
        let prepare = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .prepare_folder_move(&library, git, target.source_id, folder, cx);
        cx.spawn(async move |this, cx| {
            let prepared = prepare.await.map_err(|error| error.to_string());
            let submitted = this.update(cx, |this, cx| {
                let operation = prepared.and_then(|mutation| {
                    this.session
                        .submit_mutation(mutation)
                        .map_err(|error| format!("{error:?}"))
                });
                match operation {
                    Ok(operation) => Some(operation.into_parts()),
                    Err(error) => {
                        tracing::warn!(%error, "could not change a source's folder");
                        failed(this, cx);
                        None
                    }
                }
            });
            let Ok(Some((admission, receiver))) = submitted else {
                return;
            };
            let result = receiver.recv().await;
            let _ = this.update(cx, |this, cx| {
                if !this.session.same_library(admission) {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed { read_model, .. }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_status(read_model);
                        });
                    }
                    other => {
                        if let Ok(LibraryMutationUpdate::Error(error)) = &other {
                            tracing::warn!(%error, "a folder change changed nothing");
                        }
                        failed(this, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Cancel on Change source folder.
    pub(crate) fn cancel_source_folder(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.source_folder.update(cx, SourceFolderSheet::close);
        self.close_sheet(Sheet::SourceFolder, window, cx);
    }
}

#[cfg(test)]
#[path = "sources_controller_tests.rs"]
mod tests;
