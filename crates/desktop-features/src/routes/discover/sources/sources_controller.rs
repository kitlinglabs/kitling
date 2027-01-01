//! Drives the window's git sources, their update checks, Add from Git, and Change source folder.
//!
//! Reads and fetches run off the foreground through the supervisor; nothing runs when a Library
//! opens.

use crate::busy_backoff::BusyRetry;
use crate::routes::discover::discover_picks::DiscoverPicks;
use crate::routes::discover::sources::add_from_git::{
    ADD_TITLE, AddFromGitSheet, Begun, FetchToken, ProposedRequest, REQUEST_TITLE, host,
    library_not_open,
};
use crate::routes::discover::sources::add_from_git_view::{AddFromGitFooter, AddFromGitView};
use crate::routes::discover::sources::git_sheet_preview::{Discovered, SourceRequestRef};
use crate::routes::discover::sources::source_folder::{SourceFolderSheet, SourceTarget};
use crate::routes::discover::sources::source_folder_view::{SourceFolderFooter, SourceFolderView};
use crate::routes::discover::sources::source_presenters::{
    CHANGE_SOURCE_FOLDER, STOP_UPDATES, list_name,
};
use crate::routes::discover::sources::sources_state::{SourceActionFailure, SourcesState};
use crate::routes::query_observation::{Observed, observe};
use crate::routes::resources::resource_route::delete::SourceMemberTarget;
use crate::routes::resources::resource_route::delete::sheet::OnConfirmed;
use crate::routes::settings::sources_settings::{
    REMOVE, REMOVE_DETAIL, RemovableMember, STOP_MEMBER_DETAIL, delete_members_label,
    delete_same_named_label, keep_members_label, remove_marketplace_title, remove_members_detail,
    remove_title, same_named_detail, stop_member_title,
};
use crate::shell::library_link::LibraryLink;
use crate::shell::sheet_dialogs::{LazySheet, Sheet};
use desktop_app::library_queries::LibraryQueryKey;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::{FetchAuthority, FetchControls, GitService, SourceAccess};
use domain::identifiers::{ResourceId, UpstreamSourceId};
use domain::upstream::{ProposedSource, UpstreamSourceKind};
use engine::ids::LibraryId;
use engine::mutations::LibraryMutation;
use engine::upstream::{LibrarySkill, UpstreamMemberStatus, UpstreamSourceStatus};
use gpui::{App, AppContext as _, Context, Entity, Focusable as _, Window};
use runtime::outcomes::LibraryMutationUpdate;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(crate) const SPINNER_DELAY: Duration = Duration::from_millis(300);
const PROGRESS_POLL: Duration = Duration::from_millis(250);

/// Finding and following sources: Discover's picks and searches, marketplace follows, the
/// Library's sources and their update checks, Add from git, a source's folder, and Setup's
/// sources step. Installs go to the [`InstallFlow`](crate::routes::discover::install::install_controller::InstallFlow); the open
/// Library is read through its [`LibraryLink`].
pub(crate) struct DiscoverFlow {
    pub(crate) link: LibraryLink,
    pub(crate) install: Entity<crate::routes::discover::install::install_controller::InstallFlow>,
    /// The window's Library data folder, set again when the window switches Library.
    pub(crate) data_root: Option<std::path::PathBuf>,
    pub(crate) sources: Entity<SourcesState>,
    pub(crate) discover_picks: Entity<DiscoverPicks>,
    pub(crate) add_from_git: LazySheet<AddFromGitSheet>,
    pub(crate) add_from_git_view: Option<Entity<AddFromGitView>>,
    pub(crate) source_folder: LazySheet<SourceFolderSheet>,
    pub(crate) sources_busy_retry: BusyRetry,
    pub(super) follow_retry: BusyRetry,
    /// The marketplace being removed: Kitling stops following it once none of its sources is
    /// left.
    unfollow_when_gone: Option<ProposedSource>,
    _subscriptions: Vec<gpui::Subscription>,
}

/// What someone chose when asked about removing a source, or a marketplace with all of its
/// sources.
enum RemoveAnswer {
    Cancel,
    KeepMembers,
    DeleteMembers(Vec<SourceMemberTarget>),
}

/// Asks before removing what brings `members`: they stay without updates, or go too. Deleting is
/// offered only when the Library still holds one. The skills under its names that something else
/// brought (`same_named`) are named, and go only when asked for.
fn ask_remove(
    title: &str,
    members: &[&UpstreamMemberStatus],
    same_named: &[&engine::upstream::LibrarySkill],
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = RemoveAnswer> + use<> {
    let targets = members
        .iter()
        .filter_map(|member| {
            Some(SourceMemberTarget {
                resource_id: member.resource_id.clone(),
                name: member.name.clone(),
                kind: member.kind?,
            })
        })
        .collect::<Vec<_>>();
    let mut buttons = vec![gpui::PromptButton::cancel("Cancel")];
    let mut answers = vec![RemoveAnswer::Cancel, RemoveAnswer::KeepMembers];
    let mut detail = if targets.is_empty() {
        buttons.push(gpui::PromptButton::ok(REMOVE));
        REMOVE_DETAIL.to_owned()
    } else {
        buttons.push(gpui::PromptButton::ok(keep_members_label(targets.len())));
        buttons.push(gpui::PromptButton::new(delete_members_label(targets.len())));
        answers.push(RemoveAnswer::DeleteMembers(targets.clone()));
        let removable = members
            .iter()
            .filter_map(|member| {
                Some(RemovableMember {
                    name: member.name.clone(),
                    kind: member.kind?,
                    edited: member.locally_modified == Some(true),
                })
            })
            .collect::<Vec<_>>();
        remove_members_detail(&removable)
    };
    if !same_named.is_empty() {
        let names = same_named
            .iter()
            .map(|skill| skill.name.clone())
            .collect::<Vec<_>>();
        detail = format!("{detail}\n\n{}", same_named_detail(&names));
        // Without members left, deleting these alone would keep the source.
        if !targets.is_empty() {
            buttons.push(gpui::PromptButton::new(delete_same_named_label(
                targets.len(),
                same_named.len(),
            )));
            let mut all = targets;
            all.extend(same_named.iter().map(|skill| SourceMemberTarget {
                resource_id: skill.resource_id.clone(),
                name: skill.name.clone(),
                kind: domain::resource::ResourceKind::Skill,
            }));
            answers.push(RemoveAnswer::DeleteMembers(all));
        }
    }
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        title,
        Some(&detail),
        &buttons,
        cx,
    );
    async move {
        match answer.await {
            Ok(index) if index < answers.len() => answers.swap_remove(index),
            _ => RemoveAnswer::Cancel,
        }
    }
}

impl DiscoverFlow {
    pub(crate) fn new(
        link: LibraryLink,
        install: Entity<crate::routes::discover::install::install_controller::InstallFlow>,
        data_root: Option<std::path::PathBuf>,
        sources: Entity<SourcesState>,
        discover_picks: Entity<DiscoverPicks>,
        cx: &mut Context<Self>,
    ) -> Self {
        // A search reads the Library's own marketplace catalogs from the git cache, once.
        // A marketplace shown reads whether it is followed and which plugins are new.
        let picks = cx.observe(&discover_picks, |this: &mut Self, _, cx| {
            this.read_followed_marketplaces(cx);
            this.read_marketplace_follow(cx);
        });
        Self {
            link,
            install,
            data_root,
            sources,
            discover_picks,
            add_from_git: LazySheet::default(),
            add_from_git_view: None,
            source_folder: LazySheet::default(),
            sources_busy_retry: BusyRetry::default(),
            follow_retry: BusyRetry::default(),
            unfollow_when_gone: None,
            _subscriptions: vec![picks],
        }
    }

    pub(crate) fn set_data_root(&mut self, data_root: std::path::PathBuf) {
        self.data_root = Some(data_root);
    }

    /// Ends Add from git and the source-folder sheet when the window switches Library. It reads
    /// nothing through the link, so the session may call it while it updates.
    pub(crate) fn close_for_switch(&mut self, cx: &mut Context<Self>) {
        if let Some(sheet) = self.add_from_git.existing() {
            sheet.update(cx, AddFromGitSheet::close);
        }
        self.add_from_git_view = None;
        if let Some(sheet) = self.source_folder.existing() {
            sheet.update(cx, SourceFolderSheet::close);
        }
    }
}

impl DiscoverFlow {
    pub(crate) fn watch_sources(&mut self, library: &LibraryId, cx: &mut Context<Self>) {
        self.sources_busy_retry.reset();
        self.unfollow_when_gone = None;
        self.sources.update(cx, SourcesState::reset);
        if let Some(handle) = self.link.request_handle(cx) {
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

    pub(crate) fn retry_sources(&mut self, cx: &mut Context<Self>) {
        self.sources_busy_retry.reset();
        self.read_sources(cx);
    }

    fn read_sources(&mut self, cx: &mut Context<Self>) {
        if let Some(library) = self.link.library_id(cx) {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .request_sources(&library, cx);
            self.show_sources(cx);
        }
    }

    pub(crate) fn show_sources(&mut self, cx: &mut Context<Self>) {
        let Some((library, snapshot)) = self
            .link
            .query_snapshot::<Vec<UpstreamSourceStatus>>(&LibraryQueryKey::Sources, cx)
        else {
            return;
        };
        let observed = observe(snapshot);
        match &observed {
            Observed::NeedsRead(_) => {
                cx.global::<ApplicationSupervisor>()
                    .handle()
                    .request_sources(&library, cx);
            }
            // A busy Library is asked again quietly, with what the page shows left as it is.
            Observed::Busy { .. } if self.sources_busy_retry.schedule(cx, Self::read_sources) => {
                return;
            }
            Observed::Ready(_) => self.sources_busy_retry.reset(),
            Observed::Waiting(_) | Observed::Busy { .. } | Observed::Failed { .. } => {}
        }
        let current = matches!(observed, Observed::Ready(_));
        self.sources
            .update(cx, |sources, cx| sources.show(observed, cx));
        if current
            && let Some(catalog) = self.unfollow_when_gone.take_if(|catalog| {
                let key = engine::marketplace_follow::marketplace_key(catalog);
                self.sources
                    .read(cx)
                    .sources_of_marketplace(&key)
                    .is_empty()
            })
        {
            self.unfollow_removed_marketplace(catalog, cx);
        }
    }

    pub(crate) fn show_library_skills(&self, cx: &mut Context<Self>) {
        let Some((library, snapshot)) = self
            .link
            .query_snapshot::<Vec<LibrarySkill>>(&LibraryQueryKey::LibrarySkills, cx)
        else {
            return;
        };
        let observed = observe(snapshot);
        if observed.needs_read() {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .request_library_skills(&library, cx);
        }
        if let Some(error) = observed.error() {
            tracing::warn!(%error, "could not read the Library's skills");
        }
        if let Some(skills) = observed.into_data() {
            self.sources
                .update(cx, |sources, cx| sources.show_skills(skills, cx));
        }
    }

    pub(crate) fn check_sources(&self, only: Option<UpstreamSourceId>, cx: &mut Context<Self>) {
        let Some(library) = self.link.library_id(cx) else {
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
        let title = remove_title(&list_name(&status.source.kind));
        let members = status.members.iter().collect::<Vec<_>>();
        let same_named = status.same_named.iter().collect::<Vec<_>>();
        let answer = ask_remove(&title, &members, &same_named, window, cx);
        cx.spawn_in(window, async move |this, cx| match answer.await {
            RemoveAnswer::Cancel => {}
            RemoveAnswer::KeepMembers => {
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
            RemoveAnswer::DeleteMembers(members) => {
                let _ = cx.update(|window, cx| delete(members, window, cx));
            }
        })
        .detach();
    }

    /// Remove on a marketplace's Discover page: every plugin source from it goes, and then
    /// Kitling stops following it. Asks first, as removing one source does: its skills stay without
    /// updates, or Delete them everywhere opens the Delete sheet (which offers to uninstall
    /// any plugin a harness still loads them from).
    pub(crate) fn confirm_remove_marketplace(
        &self,
        catalog: ProposedSource,
        delete: impl FnOnce(Vec<SourceMemberTarget>, OnConfirmed, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = engine::marketplace_follow::marketplace_key(&catalog);
        let statuses = self
            .sources
            .read(cx)
            .sources_of_marketplace(&key)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        if statuses.is_empty() {
            return;
        }
        let source_ids = statuses
            .iter()
            .map(|status| status.source.id.clone())
            .collect::<Vec<_>>();
        let title = remove_marketplace_title(&catalog.url.short_name(), statuses.len());
        let members = statuses
            .iter()
            .flat_map(|status| &status.members)
            .collect::<Vec<_>>();
        let mut same_named = statuses
            .iter()
            .flat_map(|status| &status.same_named)
            .collect::<Vec<_>>();
        same_named.sort_by_key(|skill| &skill.resource_id);
        same_named.dedup_by_key(|skill| &skill.resource_id);
        let answer = ask_remove(&title, &members, &same_named, window, cx);
        cx.spawn_in(window, async move |this, cx| match answer.await {
            RemoveAnswer::Cancel => {}
            RemoveAnswer::KeepMembers => {
                let _ = this.update(cx, |this, cx| {
                    this.unfollow_when_gone = Some(catalog);
                    for source_id in source_ids {
                        this.submit_source_change(
                            source_id.clone(),
                            LibraryMutation::RemoveUpstreamSource { source_id },
                            SourceActionFailure::Remove,
                            cx,
                        );
                    }
                });
            }
            // Deleting a source's last member takes the source with it.
            RemoveAnswer::DeleteMembers(members) => {
                let on_confirmed = Box::new(move |cx: &mut App| {
                    let _ = this.update(cx, |this, _| this.unfollow_when_gone = Some(catalog));
                });
                let _ = cx.update(|window, cx| delete(members, on_confirmed, window, cx));
            }
        })
        .detach();
    }

    fn submit_source_change(
        &self,
        source_id: UpstreamSourceId,
        mutation: LibraryMutation,
        failure: SourceActionFailure,
        cx: &Context<Self>,
    ) {
        let operation = match self.link.session().read(cx).submit_mutation(mutation) {
            Ok(operation) => Some(operation),
            Err(error) => {
                tracing::warn!(?error, "could not change a source");
                None
            }
        };
        cx.spawn(async move |this, cx| {
            let answer = match operation {
                Some(operation) => Some(operation.answer().await),
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                let completed = match answer {
                    Some(answer) => {
                        let Some(result) = this.link.session().read(cx).accept(answer) else {
                            return;
                        };
                        matches!(result, Ok(LibraryMutationUpdate::Completed { .. }))
                    }
                    None => false,
                };
                this.sources.update(cx, |sources, cx| {
                    sources.action_ended(source_id, (!completed).then_some(failure), cx);
                });
            });
        })
        .detach();
    }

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
        let library = self.link.library_id(cx)?;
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

    pub(crate) fn update_source(&self, source_id: &UpstreamSourceId, cx: &mut Context<Self>) {
        let Some(library) = self.link.library_id(cx) else {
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
                    match this.link.session().read(cx).submit_mutation(*mutation) {
                        Ok(operation) => Some(operation),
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
            let Ok(Some(operation)) = submitted else {
                return;
            };
            let result = operation.answer().await;
            let _ = this.update(cx, |this, cx| {
                let Some(result) = this.link.session().read(cx).accept(result) else {
                    return;
                };
                let failed = match result {
                    Ok(LibraryMutationUpdate::Completed { read_model, .. }) => {
                        this.link.accept_status(read_model, cx);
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

    fn finish_update(&self, source_id: UpstreamSourceId, failed: bool, cx: &mut Context<Self>) {
        self.sources.update(cx, |sources, cx| {
            sources.update_ended(source_id, failed, cx);
        });
    }

    /// Pause updates or Resume updates on one source: machine-local, like its check row.
    /// A paused source is never checked automatically.
    pub(crate) fn set_source_paused(
        &self,
        source_id: UpstreamSourceId,
        paused: bool,
        cx: &Context<Self>,
    ) {
        let Some(library) = self.link.library_id(cx) else {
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
        let started = self.link.session().read(cx).begin_operation();
        let read = Self::read_marketplace(git, catalog, FetchAuthority::User, Arc::default(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Read for a Library the window has left: its scope and failure belong nowhere.
                if this.link.session().read(cx).same_library(started) {
                    this.finish_open_marketplace(source_id, result, window, cx);
                }
            });
        })
        .detach();
    }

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

    pub(crate) fn open_add_from_git(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.open_add_sheet(None, None, window, cx);
    }

    pub(crate) fn open_add_from_git_at(
        &mut self,
        install: &crate::routes::discover::discover_view::RepositoryInstall,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open_add_sheet(None, Some(install.source.url.as_str()), window, cx) {
            return;
        }
        self.add_from_git.entity(cx).update(cx, |sheet, cx| {
            sheet.set_discovered(
                install.source.clone(),
                Discovered {
                    flags: install.flags.clone(),
                },
                cx,
            );
        });
    }

    pub(crate) fn open_proposed_source(
        &mut self,
        request: SourceRequestRef,
        source: ProposedSource,
        window: &Window,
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
            None,
            window,
            cx,
        );
    }

    /// Opens Add from git, its fields made in the sheet's own window so they have the caret
    /// there, `url` typed in the first. Returns whether the sheet shows.
    fn open_add_sheet(
        &mut self,
        request: Option<ProposedRequest>,
        url: Option<&str>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.link.sheet_open(cx) {
            return false;
        }
        let sheet = self.add_from_git.entity(cx);
        sheet.update(cx, |sheet, cx| sheet.open(request, cx));
        let controller = cx.entity();
        let (titled, closing) = (sheet.clone(), sheet.clone());
        let opened = crate::shell::sheet_dialogs::open_sheet_dialog(
            self.link.sheet_dialogs(),
            Sheet::AddFromGit,
            // A proposed source made editable by a recovery becomes plain Add from git.
            move |cx| {
                if titled.read(cx).request().is_some() {
                    REQUEST_TITLE.into()
                } else {
                    ADD_TITLE.into()
                }
            },
            window,
            cx,
            move |spec, sheet_window, cx| {
                let body = cx.new(|cx| {
                    AddFromGitView::new(sheet.clone(), controller.downgrade(), sheet_window, cx)
                });
                if let Some(url) = url {
                    body.update(cx, |view, cx| view.set_url(url, sheet_window, cx));
                }
                let footer = cx.new(|cx| AddFromGitFooter::new(sheet, controller.downgrade(), cx));
                let focus = body.read(cx).focus_handle(cx);
                let submit = controller.clone();
                let spec = spec
                    .body_view(body.clone())
                    .footer_view(footer)
                    .initial_focus(move |_, _| Some(focus.clone()))
                    // Continue only fetches, so Return may press it.
                    .on_ok(move |window, cx| {
                        submit.update(cx, |this, cx| this.continue_add_from_git(window, cx));
                        false
                    })
                    .on_cancel(move |_, cx| {
                        controller.update(cx, |this, cx| {
                            if let Some(sheet) = this.add_from_git.existing() {
                                sheet.update(cx, AddFromGitSheet::close);
                            }
                            this.add_from_git_view = None;
                        });
                        true
                    });
                (spec, body)
            },
        );
        let Ok(body) = opened else {
            // Nowhere to show it: nothing is being added.
            closing.update(cx, AddFromGitSheet::close);
            return false;
        };
        self.add_from_git_view = Some(body);
        true
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one git fetch, its progress updates, and each terminal outcome"
    )]
    pub(crate) fn continue_add_from_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.add_from_git_view.clone() else {
            return;
        };
        let (url, reference, path) = view.read(cx).fields(cx);
        let Some(sheet) = self.add_from_git.existing().cloned() else {
            return;
        };
        let Some(Begun {
            source,
            skill,
            token,
        }) = sheet.update(cx, |sheet, cx| sheet.begin(&url, &reference, &path, cx))
        else {
            return;
        };
        let read = match (self.link.library_id(cx), GitService::get(cx)) {
            (Some(library), Some(git)) => Ok((library, git)),
            (None, _) => Err(library_not_open()),
            (_, None) => Err(runtime::sources::SourceError::Git(
                runtime::git::GitError::Missing,
            )),
        };
        let (library, git) = match read {
            Ok(read) => read,
            Err(error) => {
                sheet.update(cx, |sheet, cx| {
                    sheet.failed(&token, &error, cx);
                });
                return;
            }
        };
        let request = sheet
            .read(cx)
            .request()
            .map(|proposed| proposed.request.clone());
        // A Discover result's repository, still named: its flags go on, and it stays anonymous.
        let discovered = sheet.read(cx).discovered_at(source.url.as_str()).cloned();
        let authority = FetchAuthority::of_discovered(discovered.is_some());
        let progress = Arc::new(AtomicU64::new(0));
        let marketplace_source = source.clone();
        let marketplace_git = Arc::clone(&git);
        // A request installs where it was filed (user scope); the preview names that scope.
        let project_id = request
            .is_none()
            .then(|| self.install.read(cx).install_project_id(cx))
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
        let spinner = sheet;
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
        crate::shell::native_sheet::detach_in_host(window, cx, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .add_from_git
                    .existing()
                    .is_some_and(|sheet| sheet.read(cx).is_current(&token))
                {
                    // Cancelled while the files came (Escape, or a switch to another Library):
                    // the sheet open now, if any, is getting other files, and this fetch goes.
                    this.link.collect_git_cache(cx);
                    return;
                }
                let failed = match result {
                    Ok(preview) => match engine::one_click::installable(&preview.preview) {
                        Ok(()) => {
                            if let Some(sheet) = this.add_from_git.existing() {
                                sheet.update(cx, |sheet, cx| sheet.finished(&token, cx));
                            }
                            this.add_from_git_view = None;
                            this.link.close_sheet(Sheet::AddFromGit, cx);
                            // Tried again, `owner/repo@skill` reads the folder it resolved to.
                            let retry = crate::routes::discover::install::one_click_install::git_retry(
                                this.install.downgrade(),
                                &preview
                                    .kind
                                    .proposed()
                                    .unwrap_or_else(|| marketplace_source.clone()),
                                request.as_ref(),
                                authority,
                            );
                            this.install.update(cx, |flow, cx| {
                                flow.install_git(
                                    &crate::routes::discover::install::one_click_install::GitInstall {
                                        git: preview,
                                        request,
                                        plugin: None,
                                    },
                                    Some(retry),
                                    crate::routes::discover::install::one_click_install::nothing_after(),
                                    window,
                                    cx,
                                );
                            });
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
                if let Some(sheet) = this.add_from_git.existing() {
                    sheet.update(cx, |sheet, cx| sheet.failed(&token, &failed, cx));
                }
                this.link.collect_git_cache(cx);
            });
        });
    }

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
                if !this
                    .add_from_git
                    .existing()
                    .is_some_and(|sheet| sheet.read(cx).is_current(&token))
                {
                    this.link.collect_git_cache(cx);
                    return;
                }
                match result {
                    Ok(marketplace) => {
                        if let Some(sheet) = this.add_from_git.existing() {
                            sheet.update(cx, |sheet, cx| sheet.finished(&token, cx));
                        }
                        this.add_from_git_view = None;
                        this.link.close_sheet(Sheet::AddFromGit, cx);
                        // Discover takes focus on its first plugin once it shows.
                        this.show_marketplace(marketplace, flags, window, cx);
                    }
                    Err(error) => {
                        if let Some(sheet) = this.add_from_git.existing() {
                            sheet.update(cx, |sheet, cx| sheet.failed(&token, &error, cx));
                        }
                        this.link.collect_git_cache(cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn cancel_add_from_git(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sheet) = self.add_from_git.existing().cloned() {
            sheet.update(cx, AddFromGitSheet::close);
        }
        self.add_from_git_view = None;
        self.link.close_sheet(Sheet::AddFromGit, cx);
    }

    pub(crate) fn decline_add_from_git_request(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.add_from_git.existing().cloned() else {
            return;
        };
        let Some(id) = sheet
            .read(cx)
            .request()
            .map(|proposed| proposed.request.id.clone())
        else {
            return;
        };
        sheet.update(cx, AddFromGitSheet::close);
        self.add_from_git_view = None;
        self.link.close_sheet(Sheet::AddFromGit, cx);
        self.link.dismiss_proposal(id, cx);
    }

    pub(crate) fn open_change_source_folder(
        &self,
        target: SourceTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.link.sheet_open(cx) {
            return;
        }
        let sheet = self.source_folder.entity(cx);
        sheet.update(cx, |sheet, cx| sheet.open(target, cx));
        let controller = cx.entity();
        let body =
            cx.new(|cx| SourceFolderView::new(sheet.clone(), controller.downgrade(), window, cx));
        let footer =
            cx.new(|cx| SourceFolderFooter::new(sheet.clone(), controller.downgrade(), cx));
        let focus = body.read(cx).focus_handle(cx);
        let closing = sheet.clone();
        let opened = crate::shell::sheet_dialogs::open_sheet_dialog(
            self.link.sheet_dialogs(),
            Sheet::SourceFolder,
            |_| CHANGE_SOURCE_FOLDER.into(),
            window,
            cx,
            move |spec, _, _| {
                let spec = spec
                    .body_view(body)
                    .footer_view(footer)
                    .initial_focus(move |_, _| Some(focus.clone()))
                    .on_ok(move |_, cx| {
                        controller.update(cx, |this, cx| this.use_source_folder(cx));
                        false
                    })
                    .on_cancel(move |_, cx| {
                        sheet.update(cx, SourceFolderSheet::close);
                        true
                    });
                (spec, ())
            },
        );
        match opened {
            Ok(()) => self.list_source_folders(cx),
            // Nowhere to show it: no folders are listed for it.
            Err(_) => closing.update(cx, SourceFolderSheet::close),
        }
    }

    pub(crate) fn list_source_folders(&self, cx: &mut Context<Self>) {
        let Some(sheet) = self.source_folder.existing().cloned() else {
            return;
        };
        let Some((request, source_id)) = sheet
            .read(cx)
            .loading()
            .map(|(request, target)| (request, target.source_id.clone()))
        else {
            return;
        };
        let (Some(library), Some(git)) = (self.link.library_id(cx), GitService::get(cx)) else {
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

    pub(crate) fn retry_source_folders(&self, cx: &mut Context<Self>) {
        if let Some(sheet) = self.source_folder.existing().cloned() {
            sheet.update(cx, SourceFolderSheet::retry);
            self.list_source_folders(cx);
        }
    }

    pub(crate) fn use_source_folder(&self, cx: &mut Context<Self>) {
        let Some(sheet) = self.source_folder.existing().cloned() else {
            return;
        };
        let Some(target) = sheet.read(cx).chosen_target() else {
            return;
        };
        sheet.update(cx, SourceFolderSheet::close);
        self.link.close_sheet(Sheet::SourceFolder, cx);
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
        let (Some(library), Some(git)) = (self.link.library_id(cx), GitService::get(cx)) else {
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
                    this.link
                        .session()
                        .read(cx)
                        .submit_mutation(mutation)
                        .map_err(|error| format!("{error:?}"))
                });
                match operation {
                    Ok(operation) => Some(operation),
                    Err(error) => {
                        tracing::warn!(%error, "could not change a source's folder");
                        failed(this, cx);
                        None
                    }
                }
            });
            let Ok(Some(operation)) = submitted else {
                return;
            };
            let result = operation.answer().await;
            let _ = this.update(cx, |this, cx| {
                let Some(result) = this.link.session().read(cx).accept(result) else {
                    return;
                };
                match result {
                    Ok(LibraryMutationUpdate::Completed { read_model, .. }) => {
                        this.link.accept_status(read_model, cx);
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

    pub(crate) fn cancel_source_folder(&self, cx: &mut Context<Self>) {
        if let Some(sheet) = self.source_folder.existing().cloned() {
            sheet.update(cx, SourceFolderSheet::close);
        }
        self.link.close_sheet(Sheet::SourceFolder, cx);
    }
}

impl DiscoverFlow {
    pub(crate) fn add_new_members(
        &self,
        source_id: &domain::identifiers::UpstreamSourceId,
        cx: &mut Context<Self>,
    ) {
        use crate::routes::discover::sources::sources_state::SourceActionFailure;
        let Some(paths) = self.new_members_of(source_id, cx) else {
            return;
        };
        let (Some(library), true) = (
            self.link.library_id(cx),
            self.sources
                .update(cx, |sources, cx| sources.begin_update(source_id, cx)),
        ) else {
            return;
        };
        let add = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .add_new_members(
                &library,
                desktop_app::supervisor::sources::SourceAccess::of_app(self.data_root.clone(), cx),
                source_id.clone(),
                paths,
                cx,
            );
        let source_id = source_id.clone();
        cx.spawn(async move |this, cx| {
            let result = add.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = &result {
                    tracing::warn!(%error, "could not add a source's new skills");
                }
                let failed = result
                    .is_err()
                    .then_some(SourceActionFailure::AddNewMembers);
                this.sources.update(cx, |sources, cx| {
                    sources.new_members_ended(source_id, failed, cx);
                });
            });
        })
        .detach();
    }

    /// Skip on a source's new skills: they are never offered again on this machine.
    pub(crate) fn skip_new_members(
        &self,
        source_id: &domain::identifiers::UpstreamSourceId,
        cx: &mut Context<Self>,
    ) {
        use crate::routes::discover::sources::sources_state::SourceActionFailure;
        let Some(paths) = self.new_members_of(source_id, cx) else {
            return;
        };
        let (Some(library), true) = (
            self.link.library_id(cx),
            self.sources
                .update(cx, |sources, cx| sources.begin_update(source_id, cx)),
        ) else {
            return;
        };
        let skip = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .record_update_check(
                &library,
                source_id.clone(),
                engine::upstream::UpdateCheckWrite::SkipNewMembers { paths },
                cx,
            );
        let source_id = source_id.clone();
        cx.spawn(async move |this, cx| {
            let result = skip.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = &result {
                    tracing::warn!(%error, "could not skip a source's new skills");
                }
                let failed = result
                    .is_err()
                    .then_some(SourceActionFailure::SkipNewMembers);
                this.sources.update(cx, |sources, cx| {
                    sources.new_members_ended(source_id, failed, cx);
                });
            });
        })
        .detach();
    }

    fn new_members_of(
        &self,
        source_id: &domain::identifiers::UpstreamSourceId,
        cx: &App,
    ) -> Option<Vec<Option<domain::upstream::UpstreamPath>>> {
        let sources = self.sources.read(cx);
        let paths = sources.status(source_id)?.new_members().to_vec();
        (!paths.is_empty()).then_some(paths)
    }
}

#[cfg(test)]
#[path = "sources_controller_tests.rs"]
mod tests;
