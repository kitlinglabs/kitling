//! Git sources and update checks for the app's windows.
//!
//! They run off the foreground on the registered runtime: the app's one `git`, adding a git source, reading and checking sources,
//! reading an update or a moved folder for review, applying updates (Update automatically,
//! Update, Use update), recording skips and notifications, the daily check, and collecting the
//! git cache. Nothing here runs when a Library opens; `git` is looked
//! for only by a fetch.
//!
//! **The app's `git`** ([`GitService`]) is shared by every window and the command-line host, so
//! at most one fetch runs at a time. Its cache is machine-wide (`<support>/cache/git`), except
//! when the app is started with `--data-dir`: a scratch build keeps its cache under that folder
//! and never touches the real one. Views tested apart from the app have none, so no test starts
//! `git`.

use super::{SupervisorHandle, SupervisorRequestError};
use crate::catalog::CatalogService;
use crate::diagnostics::{self, Milestone};
use crate::library_queries::{CachedQueryValue, HarnessPluginsRead, LibraryQueryKey};
use domain::identifiers::UpstreamSourceId;
use domain::upstream::{ProposedSource, UpstreamPath};
use engine::{
    ids::LibraryId,
    upstream::{UpdateCheckWrite, UpstreamSourceStatus},
};
use gpui::{App, AppContext as _, Global, Task};
use runtime::git::sources::{Caller, GitSources};
use runtime::library::LibraryRuntime;
use runtime::sources::{GitPreview, Marketplace, SourceError, UpdateAccess};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// The app's one `git` for sources.
#[derive(Clone)]
pub struct GitService {
    sources: Arc<GitSources>,
}

impl Global for GitService {}

impl GitService {
    /// Installs the service. With an explicit `--data-dir`, the git cache lives under it.
    pub fn install(explicit_data_dir: Option<&Path>, cx: &mut App) {
        cx.set_global(Self {
            sources: Arc::new(GitSources::new(
                explicit_data_dir.map(runtime::git::cache_directory),
            )),
        });
    }

    /// The installed `git`, if the app has one.
    pub fn get(cx: &App) -> Option<Arc<GitSources>> {
        cx.try_global::<Self>()
            .map(|service| Arc::clone(&service.sources))
    }
}

/// How sources are reached from the app: its `git`, and the Kitling catalog of the window's
/// Library for picks. Either can be missing (views tested apart from the app have neither).
#[derive(Clone)]
pub struct SourceAccess {
    git: Option<Arc<GitSources>>,
    catalog: Option<CatalogService>,
    data_root: Option<PathBuf>,
}

impl SourceAccess {
    /// The app's access for the Library at `data_root`.
    pub fn of_app(data_root: Option<PathBuf>, cx: &App) -> Self {
        Self {
            git: GitService::get(cx),
            catalog: CatalogService::get(cx),
            data_root,
        }
    }

    /// Runs `work` with the runtime's view of this access. Reads the catalog's small files, so
    /// call it off the foreground.
    fn with<T>(&self, work: impl FnOnce(UpdateAccess<'_>) -> T) -> T {
        let catalog = self
            .catalog
            .as_ref()
            .map(|service| service.current(self.data_root.as_deref()));
        work(UpdateAccess {
            git: self.git.as_deref(),
            catalog: catalog.as_deref(),
            transport: self.catalog.as_ref().map(CatalogService::transport),
        })
    }
}

/// How long after a Library opens the first daily update check may run: never at open.
pub(crate) const FIRST_CHECK_DELAY: Duration = Duration::from_mins(5);
/// How often the daily check looks for sources due (each is checked at most daily).
const CHECK_TICK: Duration = Duration::from_hours(1);
/// How often the Kitling picks are refreshed by the daily check.
const CATALOG_REFRESH_INTERVAL: Duration = Duration::from_hours(24);
/// How long a Library's teardown waits for a cancelled fetch to stop: the watchdog kills the
/// `git` process group within a poll, so this bounds a stuck read, not the usual case.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// When the daily pass refreshes the Kitling picks: at most once per
/// [`CATALOG_REFRESH_INTERVAL`] after one completed. A refresh that did not complete (offline)
/// is tried again at the next pass rather than a day later.
#[derive(Default)]
struct CatalogRefresh {
    completed_at: Option<std::time::Instant>,
}

impl CatalogRefresh {
    /// Whether a pass starting at `now` refreshes the picks.
    fn begin(&self, now: std::time::Instant) -> bool {
        self.completed_at
            .is_none_or(|at| now.duration_since(at) >= CATALOG_REFRESH_INTERVAL)
    }

    /// Settles a refresh begun at `at`; `completed` is whether it completed.
    const fn settle(&mut self, completed: bool, at: std::time::Instant) {
        if completed {
            self.completed_at = Some(at);
        }
    }
}

/// Something a daily pass found that the person should hear about outside any window. The
/// supervisor only states the fact; the [`SourceNotifier`] the shell installs words it.
#[derive(Clone, Debug)]
pub enum SourceNotice {
    /// A source a daily pass left something waiting on (at most one per source per day).
    Update {
        status: Box<UpstreamSourceStatus>,
        notice: runtime::sources::UpdateNotice,
    },
    /// New plugins in a followed marketplace.
    NewPlugins(runtime::marketplace_follows::NewPlugins),
}

/// Shows [`SourceNotice`]s, installed by the composition root. Without one (tests, the verify
/// sandbox) notices are dropped.
#[derive(Clone)]
pub struct SourceNotifier(pub std::rc::Rc<NotifySource>);

/// Shows one [`SourceNotice`].
pub(crate) type NotifySource = dyn Fn(&SourceNotice, &mut App);

impl Global for SourceNotifier {}

fn notify(notice: &SourceNotice, cx: &mut App) {
    if let Some(notifier) = cx.try_global::<SourceNotifier>().cloned() {
        (notifier.0)(notice, cx);
    }
}

/// A skill the daily pass updated on its own (Update automatically), with its source's kind,
/// for "<name> updated from <source>" with Undo.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppliedUpdate {
    /// The source the update came from; presentation names it.
    pub source: domain::upstream::UpstreamSourceKind,
    pub member: runtime::sources::UpdatedMember,
}

/// Each member `outcomes` changed, with its source's kind.
fn applied_updates(
    runtime: &LibraryRuntime,
    outcomes: &[(UpstreamSourceId, runtime::sources::UpdateOutcome)],
) -> Vec<AppliedUpdate> {
    let changed = outcomes.iter().any(|(_, outcome)| {
        matches!(outcome, runtime::sources::UpdateOutcome::Applied { updated, .. } if !updated.is_empty())
    });
    if !changed {
        return Vec::new();
    }
    let statuses = runtime::sources::source_statuses(runtime).unwrap_or_else(|failure| {
        tracing::warn!(error = %failure.detail, "could not name the updated sources");
        Vec::new()
    });
    outcomes
        .iter()
        .filter_map(|(source_id, outcome)| match outcome {
            runtime::sources::UpdateOutcome::Applied { updated, .. } => {
                let source = statuses
                    .iter()
                    .find(|status| status.source.id == *source_id)
                    .map(|status| status.source.kind.clone())?;
                Some(updated.iter().map(move |member| AppliedUpdate {
                    source: source.clone(),
                    member: member.clone(),
                }))
            }
            runtime::sources::UpdateOutcome::Failed(_) => None,
        })
        .flatten()
        .collect()
}

/// What one daily pass found to tell the user.
#[derive(Default)]
struct PassFindings {
    /// Skills an update changed on its own, each with the version it had just before.
    applied: Vec<AppliedUpdate>,
    /// Sources the pass left something waiting on, recorded as notified, with why.
    updates: Vec<(UpstreamSourceStatus, runtime::sources::UpdateNotice)>,
    /// Followed marketplaces with new plugins, recorded as notified.
    new_plugins: Vec<runtime::marketplace_follows::NewPlugins>,
    /// Whether the Kitling picks refresh completed.
    refreshed: bool,
}

/// Submits `mutation` through the write FIFO as the app and waits for its outcome: the
/// automatic resolve of Update automatically, which only the app actor may submit, or a
/// harness plugin brought in from its marketplace.
fn submit_as_app(
    runtime: &LibraryRuntime,
    mutation: engine::mutations::LibraryMutation,
) -> Result<engine::mutations::MutationOutcome, runtime::errors::CommandFailure> {
    match runtime
        .submit_mutation(mutation, engine::operation::Actor::app())?
        .recv_blocking()?
        .result
    {
        engine::commands::CommandResult::Mutation { outcome, .. } => Ok(outcome),
        _ => Err(runtime::errors::CommandFailure {
            class: engine::errors::FailureClass::Unexpected,
            detail: "the Library answered a mutation with another result".to_owned(),
        }),
    }
}

/// Applies every offered update that waits on no edited member, as the app (Update
/// automatically). Failures are logged and leave the update offered.
fn apply_updates(
    runtime: &LibraryRuntime,
    access: &SourceAccess,
    caller: Caller<'_>,
) -> Vec<(UpstreamSourceId, runtime::sources::UpdateOutcome)> {
    access
        .with(|update| {
            runtime::sources::apply_offered_updates(runtime, update, caller, |mutation| {
                submit_as_app(runtime, mutation).map(|_| ())
            })
        })
        .unwrap_or_else(|failure| {
            tracing::warn!(error = %failure.detail, "could not apply the offered updates");
            Vec::new()
        })
}

/// What one daily pass does.
#[derive(Clone, Copy, Debug)]
struct PassPlan {
    /// Due sources are checked: automatic work is not paused.
    checks: bool,
    /// Update automatically is on: every offered update that waits on no edited member applies.
    automatic: bool,
    /// The Kitling picks are refreshed (at most daily).
    refresh_catalog: bool,
}

/// One pass of the daily check, off the foreground: the git cache is collected every pass;
/// with `plan.checks`, the Kitling picks are refreshed when `plan.refresh_catalog`, due sources
/// are checked, and with `plan.automatic` every offered update that waits on no edited member
/// applies. The sources the pass left something waiting on are recorded as notified (a
/// notification is shown only once recorded, at most daily per source).
fn daily_pass(
    runtime: &LibraryRuntime,
    access: &SourceAccess,
    root: &Path,
    plan: PassPlan,
    cancel: &AtomicBool,
) -> PassFindings {
    let PassPlan {
        checks,
        automatic,
        refresh_catalog,
    } = plan;
    let mut notify = Vec::new();
    let mut applied = Vec::new();
    let mut new_plugins = Vec::new();
    let mut refreshed = false;
    if checks {
        if refresh_catalog && let Some(catalog) = &access.catalog {
            refreshed = catalog.refresh(Some(root)).is_ok();
            if !refreshed {
                tracing::info!("the daily Kitling picks refresh did not complete");
            }
        }
        let now = chrono::Utc::now().timestamp_millis();
        let caller = Caller::app(cancel);
        match access.with(|update| runtime::sources::check_due(runtime, update, now, caller)) {
            Ok(_) => {
                let outcomes = if automatic {
                    apply_updates(runtime, access, caller)
                } else {
                    Vec::new()
                };
                applied = applied_updates(runtime, &outcomes);
                match runtime::sources::record_update_notifications(runtime, &outcomes, now) {
                    Ok(notices) => notify = notices,
                    Err(failure) => {
                        tracing::warn!(error = %failure.detail, "could not record notifications");
                    }
                }
            }
            Err(failure) => {
                tracing::warn!(error = %failure.detail, "the daily update check failed");
            }
        }
        // Followed marketplaces: sources the
        // user chose, so their catalogs are read with the user's credentials.
        if let Some(git) = &access.git {
            match runtime::marketplace_follows::check_followed(runtime, git, now, caller) {
                Ok(offers) => new_plugins = offers,
                Err(failure) => {
                    tracing::warn!(error = %failure.detail, "the followed marketplaces check failed");
                }
            }
            // Git plugins whose harness records no commit Kitling can read them at come in from
            // their marketplaces (with bringing in plugins and Harness checks on).
            if let Err(failure) = runtime::sources::harness_plugins::adopt_awaiting_plugins(
                runtime,
                git,
                now,
                caller,
                |mutation| submit_as_app(runtime, mutation),
            ) {
                tracing::warn!(error = %failure.detail, "could not bring in harness plugins from their marketplaces");
            }
        }
    }
    if let Some(git) = &access.git
        && let Err(error) = runtime::sources::collect_cache(runtime, git, Caller::app(cancel))
    {
        tracing::info!(%error, "could not collect the git cache");
    }
    PassFindings {
        applied,
        updates: notify,
        new_plugins,
        refreshed,
    }
}

/// The daily update check of one registered Library.
///
/// It waits [`FIRST_CHECK_DELAY`] (so opening a Library never starts `git`), then every
/// [`CHECK_TICK`] runs [`daily_pass`] and wakes the windows that list sources. Missed checks
/// merge into the next pass. Tearing the Library down cancels a pass in flight and ends the
/// task.
pub(super) fn spawn_update_checks(
    cx: &App,
    state: std::rc::Weak<std::cell::RefCell<super::registry::LibraryRegistry>>,
    library: LibraryId,
    runtime: Arc<LibraryRuntime>,
    data_root: PathBuf,
) -> Task<()> {
    cx.spawn(async move |cx| {
        let shutdown = runtime.scheduler().shutdown_signal();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut delay = FIRST_CHECK_DELAY;
        let mut catalog = CatalogRefresh::default();
        loop {
            // The wait never outlives the Library's teardown.
            let timer = cx.background_executor().timer(delay);
            if runtime::scheduling::delay_unless_shutdown(&shutdown, timer).await
                == runtime::scheduling::Delay::Shutdown
            {
                return;
            }
            delay = CHECK_TICK;
            let Some(registry) = state.upgrade() else {
                return;
            };
            let paused = registry
                .borrow()
                .libraries
                .get(&library)
                .is_none_or(|registration| registration.scheduler.automatic_paused());
            drop(registry);
            let (automatic, access) = cx.update(|cx| {
                (
                    crate::preference_writer::update_automatically(cx),
                    SourceAccess::of_app(Some(data_root.clone()), cx),
                )
            });
            // Sources are checked whatever Update automatically says; it decides whether an
            // update found applies or waits for Update.
            let checks = !paused;
            let started = std::time::Instant::now();
            let refresh_catalog = checks && catalog.begin(started);
            let pass_runtime = Arc::clone(&runtime);
            let root = data_root.clone();
            let pass_cancel = Arc::clone(&cancel);
            let plan = PassPlan {
                checks,
                automatic,
                refresh_catalog,
            };
            let pass = cx.background_spawn(async move {
                daily_pass(&pass_runtime, &access, &root, plan, &pass_cancel)
            });
            let stopped = shutdown.recv();
            futures::pin_mut!(stopped);
            let findings = match futures::future::select(pass, stopped).await {
                futures::future::Either::Left((pass, _)) => pass,
                futures::future::Either::Right((_, pass)) => {
                    // Teardown: stop the fetch in flight and give its watchdog a moment to kill
                    // the `git` process group.
                    cancel.store(true, Ordering::Relaxed);
                    let timer = cx.background_executor().timer(SHUTDOWN_WAIT);
                    let _ = futures::future::select(pass, timer).await;
                    return;
                }
            };
            catalog.settle(findings.refreshed, started);
            cx.update(|cx| {
                for (status, notice) in &findings.updates {
                    notify(
                        &SourceNotice::Update {
                            status: Box::new(status.clone()),
                            notice: notice.clone(),
                        },
                        cx,
                    );
                }
                for offer in &findings.new_plugins {
                    notify(&SourceNotice::NewPlugins(offer.clone()), cx);
                }
            });
            if let Some(registry) = state.upgrade() {
                let mut registry = registry.borrow_mut();
                super::proposals::updates_applied(&mut registry, &library, &findings.applied);
                super::proposals::sources_changed(&mut registry, &library);
            }
        }
    })
}

/// Runs `work` off the foreground with a cancel flag the Library's teardown sets. On teardown
/// it waits at most [`SHUTDOWN_WAIT`] for the work (and its `git` process group) to stop.
fn until_shutdown<T: Send + Unpin + 'static>(
    runtime: &LibraryRuntime,
    cx: &App,
    work: impl FnOnce(&AtomicBool) -> Result<T, SupervisorRequestError> + Send + 'static,
) -> Task<Result<T, SupervisorRequestError>> {
    until_shutdown_or_cancel(runtime, cx, Arc::default(), work)
}

/// [`until_shutdown`], with `cancel` the caller can also set (Cancel in a sheet).
fn until_shutdown_or_cancel<T: Send + Unpin + 'static>(
    runtime: &LibraryRuntime,
    cx: &App,
    cancel: Arc<AtomicBool>,
    work: impl FnOnce(&AtomicBool) -> Result<T, SupervisorRequestError> + Send + 'static,
) -> Task<Result<T, SupervisorRequestError>> {
    let shutdown = runtime.scheduler().shutdown_signal();
    let flag = Arc::clone(&cancel);
    let work = cx.background_spawn(async move { work(&flag) });
    let executor = cx.background_executor().clone();
    cx.background_spawn(async move {
        let stopped = shutdown.recv();
        futures::pin_mut!(stopped);
        match futures::future::select(work, stopped).await {
            futures::future::Either::Left((done, _)) => done,
            futures::future::Either::Right((_, work)) => {
                cancel.store(true, Ordering::Relaxed);
                match futures::future::select(work, executor.timer(SHUTDOWN_WAIT)).await {
                    futures::future::Either::Left((done, _)) => done,
                    futures::future::Either::Right(_) => Err(SupervisorRequestError::Closed),
                }
            }
        }
    })
}

/// Whose authority an app fetch carries (sources plan, Decisions → Access).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FetchAuthority {
    /// An address the user typed or a source they added: their git credentials.
    User,
    /// A repository discovery found (a GitHub search result): none of the user's authority,
    /// with the app's own wait and fetch limits.
    Anonymous,
}

impl FetchAuthority {
    /// How a git source is read: anonymously when discovery found it (on every re-read too),
    /// else with the user's credentials.
    #[must_use]
    pub const fn of_discovered(discovered: bool) -> Self {
        if discovered {
            Self::Anonymous
        } else {
            Self::User
        }
    }

    /// The app's caller with this authority.
    pub const fn caller(self, cancel: &AtomicBool) -> Caller<'_> {
        match self {
            Self::User => Caller::app(cancel),
            Self::Anonymous => Caller::app(cancel).anonymous(),
        }
    }
}

/// How an app fetch runs: whose authority it carries, the flag that stops it, and, when given,
/// where it holds the bytes received so far.
#[derive(Clone, Debug)]
pub struct FetchControls {
    pub authority: FetchAuthority,
    pub cancel: Arc<AtomicBool>,
    pub progress: Option<Arc<AtomicU64>>,
}

impl FetchControls {
    /// A fetch with `authority` that only the Library's teardown stops and that reports no
    /// progress.
    #[must_use]
    pub fn new(authority: FetchAuthority) -> Self {
        Self {
            authority,
            cancel: Arc::default(),
            progress: None,
        }
    }

    /// Stops the fetch once `cancel` is set.
    #[must_use]
    pub fn cancelled_by(self, cancel: Arc<AtomicBool>) -> Self {
        Self { cancel, ..self }
    }

    /// Holds the bytes received so far in `progress`.
    #[must_use]
    pub fn reporting_to(self, progress: Arc<AtomicU64>) -> Self {
        Self {
            progress: Some(progress),
            ..self
        }
    }

    /// The app's caller for this fetch.
    fn caller(&self) -> Caller<'_> {
        let caller = self.authority.caller(&self.cancel);
        self.progress
            .as_deref()
            .map_or(caller, |progress| caller.with_progress(progress))
    }
}

impl SupervisorHandle {
    /// Fetches `source` under `controls` and reads what installing it into `project_id` (user
    /// scope when `None`) would do. With `skill` (`owner/repo@skill`), `source` is first
    /// narrowed to that skill's folder (`runtime::sources::skill_source`).
    #[expect(
        clippy::too_many_arguments,
        reason = "the Library, its git, the source with its skill, the scope, and the fetch's controls"
    )]
    pub fn preview_git(
        &self,
        library: &LibraryId,
        git: Arc<GitSources>,
        source: ProposedSource,
        skill: Option<String>,
        project_id: Option<String>,
        controls: FetchControls,
        cx: &App,
    ) -> Task<Result<GitPreview, SourceError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return Task::ready(Err(SourceError::Library(
                SupervisorRequestError::NotOpen.to_string(),
            )));
        };
        cx.background_spawn(async move {
            let source = match skill {
                Some(skill) => {
                    runtime::sources::skill_source(&git, &source, &skill, controls.caller())?
                }
                None => source,
            };
            runtime::sources::preview_git(
                &runtime,
                &git,
                &source,
                project_id.as_deref(),
                controls.caller(),
            )
        })
    }

    /// Fetches one plugin of a marketplace under `controls` and previews it for install.
    #[expect(
        clippy::too_many_arguments,
        reason = "the Library, its git, the plugin with its marketplace, the scope, and the fetch's controls"
    )]
    pub fn preview_plugin(
        &self,
        library: &LibraryId,
        git: Arc<GitSources>,
        marketplace: Arc<Marketplace>,
        plugin: domain::upstream::UpstreamName,
        project_id: Option<String>,
        controls: FetchControls,
        cx: &App,
    ) -> Task<Result<GitPreview, SourceError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return Task::ready(Err(SourceError::Library(
                SupervisorRequestError::NotOpen.to_string(),
            )));
        };
        cx.background_spawn(async move {
            runtime::sources::preview_plugin(
                &runtime,
                &git,
                &marketplace,
                &plugin,
                project_id.as_deref(),
                controls.caller(),
            )
        })
    }

    /// Reads every source with its members and last update check into the Library's query
    /// store, unless it holds them current or a read runs. Every window hears of the answer
    /// through [`LibraryQueryKey::Sources`], and again whenever the sources change.
    pub fn request_sources(&self, library: &LibraryId, cx: &App) {
        self.request_store_read(
            library,
            LibraryQueryKey::Sources,
            Milestone::SourcesRead,
            |runtime| {
                runtime::sources::source_statuses(runtime)
                    .map(|statuses| CachedQueryValue::Sources(Arc::new(statuses)))
            },
            cx,
        );
    }

    /// Reads every Skill of the Library by name, for Discover's "In your Library", as
    /// [`Self::request_sources`] reads the sources ([`LibraryQueryKey::LibrarySkills`]).
    pub fn request_library_skills(&self, library: &LibraryId, cx: &App) {
        self.request_store_read(
            library,
            LibraryQueryKey::LibrarySkills,
            Milestone::LibrarySkillsRead,
            |runtime| {
                runtime::sources::library_skills(runtime)
                    .map(|skills| CachedQueryValue::LibrarySkills(Arc::new(skills)))
            },
            cx,
        );
    }

    /// Reads what Kitling did with the plugins the harnesses load, from the last observation,
    /// and what each plugin it brought in left out, from the harnesses' installed copies, as
    /// [`Self::request_sources`] reads the sources ([`LibraryQueryKey::HarnessPlugins`]).
    pub fn request_harness_plugins(&self, library: &LibraryId, cx: &App) {
        self.request_store_read(
            library,
            LibraryQueryKey::HarnessPlugins,
            Milestone::HarnessPluginsRead,
            |runtime| {
                let report = runtime::sources::harness_plugins::harness_plugins(runtime)?;
                let sources = runtime::sources::harness_plugins::harness_plugin_sources(runtime)
                    .unwrap_or_else(|error| {
                        tracing::warn!(%error, "could not read what brought-in plugins left out");
                        Vec::new()
                    });
                Ok(CachedQueryValue::HarnessPlugins(Arc::new(
                    HarnessPluginsRead { report, sources },
                )))
            },
            cx,
        );
    }

    /// [`Self::request_harness_plugins`], whatever the store holds: what the harnesses load and
    /// the settings that bring their plugins in change without a commit, so opening Settings
    /// reads them again.
    pub fn read_harness_plugins_again(&self, library: &LibraryId, cx: &App) {
        if let Some(registration) = self.state.borrow_mut().libraries.get_mut(library) {
            registration
                .queries
                .invalidate(&LibraryQueryKey::HarnessPlugins);
        }
        self.request_harness_plugins(library, cx);
    }

    /// Reads `key` off the foreground with `read` into the Library's query store, unless the
    /// store holds it current or a read of it runs, then tells every window. A read the store
    /// stopped waiting for (the key went stale again, the Library closed) lands on nothing.
    /// The read is timed as `milestone`.
    fn request_store_read(
        &self,
        library: &LibraryId,
        key: LibraryQueryKey,
        milestone: Milestone,
        read: fn(&LibraryRuntime) -> Result<CachedQueryValue, runtime::errors::CommandFailure>,
        cx: &App,
    ) {
        let (admission, runtime) = {
            let mut state = self.state.borrow_mut();
            let Some(registration) = state.libraries.get_mut(library) else {
                return;
            };
            if !registration.queries.wants_read(&key) {
                return;
            }
            (
                registration.queries.admit_read(key),
                Arc::clone(&registration.runtime),
            )
        };
        let read = cx.background_spawn(async move {
            let _interval = diagnostics::interval(milestone);
            read(&runtime)
        });
        let state = std::rc::Rc::downgrade(&self.state);
        let library = library.clone();
        cx.spawn(async move |_| {
            let result = read.await.map_err(|failure| {
                runtime::errors::SupervisorError::Request(engine::errors::RequestError::Storage {
                    detail: failure.detail,
                })
            });
            let Some(state) = state.upgrade() else {
                return;
            };
            let mut state = state.borrow_mut();
            let accepted = state
                .libraries
                .get_mut(&library)
                .is_some_and(|registration| registration.queries.complete_read(&admission, result));
            if accepted {
                super::subscriber_delivery::deliver_query_update(
                    &mut state,
                    &library,
                    admission.key(),
                );
            }
        })
        .detach();
    }

    /// Shares a Skill's current files (text or not) into the marketplace clone the user chose
    /// at `marketplace`, in the layout that repository has, and records the publication
    /// (`runtime::marketplace_publish::share_to_folder`). Returns the paths written; the user
    /// commits them.
    pub fn share_to_marketplace(
        &self,
        library: &LibraryId,
        resource_id: domain::identifiers::ResourceId,
        marketplace: std::path::PathBuf,
        cx: &App,
    ) -> Task<Result<Vec<std::path::PathBuf>, SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime::marketplace_publish::share_to_folder(&runtime, &resource_id, &marketplace)
                .map_err(SupervisorRequestError::Failed)
        })
    }

    /// Checks one source now, or every source but the paused ones for `None`, one at a time,
    /// and reads them all again for every window on the Library. A failed check is recorded on
    /// its source. With Update automatically on (`automatic`), every offered update that waits
    /// on no edited member then applies, as the daily pass does: each applied update offers its
    /// Undo.
    pub fn check_sources(
        &self,
        library: &LibraryId,
        access: SourceAccess,
        only: Option<UpstreamSourceId>,
        automatic: bool,
        cx: &App,
    ) -> Task<Result<(), SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        let check = until_shutdown(&Arc::clone(&runtime), cx, move |cancel| {
            let now = chrono::Utc::now().timestamp_millis();
            let caller = Caller::app(cancel);
            let statuses = access
                .with(|update| {
                    runtime::sources::check_where(&runtime, update, now, caller, |statuses| {
                        engine::upstream::sources_to_check(statuses, only.as_ref())
                    })
                })
                .map_err(SupervisorRequestError::Command)?;
            if !automatic {
                return Ok((Ok(statuses), Vec::new()));
            }
            let outcomes = apply_updates(&runtime, &access, caller);
            let applied = applied_updates(&runtime, &outcomes);
            // Applied updates are published even when the statuses can't be read again.
            let statuses = runtime::sources::source_statuses(&runtime)
                .map_err(SupervisorRequestError::Command);
            Ok((statuses, applied))
        });
        let state = std::rc::Rc::downgrade(&self.state);
        let library = library.clone();
        cx.spawn(async move |_| {
            let (statuses, applied) = check.await?;
            let Some(registry) = state.upgrade() else {
                return statuses.map(drop);
            };
            let mut registry = registry.borrow_mut();
            if !applied.is_empty() {
                super::proposals::updates_applied(&mut registry, &library, &applied);
                super::proposals::sources_changed(&mut registry, &library);
            }
            match statuses {
                // The list as the check left it is what a read would bring now.
                Ok(statuses) => {
                    super::subscriber_delivery::publish_sources(&mut registry, &library, statuses);
                    Ok(())
                }
                Err(error) => {
                    super::proposals::sources_changed(&mut registry, &library);
                    Err(error)
                }
            }
        })
    }

    /// Reads the update `source_id` offers and makes it ready to apply for Update. Nothing is
    /// submitted; the caller submits the resolve through the window's write path.
    pub fn prepare_source_update(
        &self,
        library: &LibraryId,
        access: SourceAccess,
        source_id: UpstreamSourceId,
        cx: &App,
    ) -> Task<Result<Option<runtime::sources::UpdateApply>, SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        until_shutdown(&Arc::clone(&runtime), cx, move |cancel| {
            let status = runtime::sources::source_status(&runtime, &source_id)
                .map_err(SupervisorRequestError::Command)?;
            access
                .with(|update| {
                    runtime::sources::prepare_update(&runtime, update, &status, Caller::app(cancel))
                })
                .map_err(|error| {
                    SupervisorRequestError::Failed(runtime::sources::failure_text(
                        &error,
                        &status.source.kind,
                    ))
                })
        })
    }

    /// See changes on a waiting update: what the update `source_id` holds or offers for
    /// `resource_id` would change in its current version `head`. `None` when no update waits.
    pub fn read_waiting_update_changes(
        &self,
        library: &LibraryId,
        access: SourceAccess,
        source_id: UpstreamSourceId,
        resource_id: domain::identifiers::ResourceId,
        head: domain::identifiers::RevisionId,
        cx: &App,
    ) -> Task<Result<Option<engine::revision_changes::RevisionChanges>, SupervisorRequestError>>
    {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        until_shutdown(&Arc::clone(&runtime), cx, move |cancel| {
            let status = runtime::sources::source_status(&runtime, &source_id)
                .map_err(SupervisorRequestError::Command)?;
            access
                .with(|update| {
                    runtime::revision_changes::waiting_update_changes(
                        &runtime,
                        update,
                        &status,
                        &resource_id,
                        &head,
                        Caller::app(cancel),
                    )
                })
                .map_err(|error| {
                    SupervisorRequestError::Failed(runtime::sources::failure_text(
                        &error,
                        &status.source.kind,
                    ))
                })
        })
    }

    /// Change source folder: reads `source_id`'s repository at `folder` and answers it as
    /// Kitling applies an update, for the app to submit.
    pub fn prepare_folder_move(
        &self,
        library: &LibraryId,
        git: Arc<GitSources>,
        source_id: UpstreamSourceId,
        folder: Option<UpstreamPath>,
        cx: &App,
    ) -> Task<Result<engine::mutations::LibraryMutation, SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        until_shutdown(&Arc::clone(&runtime), cx, move |cancel| {
            let status = runtime::sources::source_status(&runtime, &source_id)
                .map_err(SupervisorRequestError::Command)?;
            // Over ssh the excerpt is text the server could steer, so only the kind shows.
            runtime::sources::prepare_new_folder(
                &runtime,
                &git,
                &status,
                folder,
                Caller::app(cancel),
            )
            .map_err(|error| {
                SupervisorRequestError::Failed(runtime::sources::failure_text(
                    &error,
                    &status.source.kind,
                ))
            })
        })
    }

    /// The folders a git source could move to (Change source folder).
    pub fn list_source_folders(
        &self,
        library: &LibraryId,
        git: Arc<GitSources>,
        source_id: UpstreamSourceId,
        cx: &App,
    ) -> Task<Result<Vec<Option<UpstreamPath>>, SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        until_shutdown(&Arc::clone(&runtime), cx, move |cancel| {
            let status = runtime::sources::source_status(&runtime, &source_id)
                .map_err(SupervisorRequestError::Command)?;
            runtime::sources::folder_candidates(&git, &status, Caller::app(cancel)).map_err(
                |error| {
                    SupervisorRequestError::Failed(runtime::sources::failure_text(
                        &error,
                        &status.source.kind,
                    ))
                },
            )
        })
    }

    /// Add on a source's new skills: installs the new members at `paths` into `source_id`, taking
    /// the update that brought them first, submitted as the app
    /// (`runtime::sources::new_members::add_new_members`). Skip is
    /// [`Self::record_update_check`] with `UpdateCheckWrite::SkipNewMembers`.
    pub fn add_new_members(
        &self,
        library: &LibraryId,
        access: SourceAccess,
        source_id: UpstreamSourceId,
        paths: Vec<Option<UpstreamPath>>,
        cx: &App,
    ) -> Task<Result<(), SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        until_shutdown(&Arc::clone(&runtime), cx, move |cancel| {
            let status = runtime::sources::source_status(&runtime, &source_id)
                .map_err(SupervisorRequestError::Command)?;
            access
                .with(|update| {
                    runtime::sources::new_members::add_new_members(
                        &runtime,
                        update,
                        &status,
                        &paths,
                        Caller::app(cancel),
                        |mutation| submit_as_app(&runtime, mutation).map(|_| ()),
                    )
                })
                .map_err(|error| {
                    SupervisorRequestError::Failed(runtime::sources::failure_text(
                        &error,
                        &status.source.kind,
                    ))
                })
        })
    }

    /// Records a skipped update, or a paused or resumed source, machine-locally; every window
    /// reads the sources again once it is recorded.
    pub fn record_update_check(
        &self,
        library: &LibraryId,
        source_id: UpstreamSourceId,
        write: UpdateCheckWrite,
        cx: &App,
    ) -> Task<Result<(), SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        let recorded = cx.background_spawn(async move {
            runtime::sources::record_update_check(&runtime, &source_id, write)
                .map_err(SupervisorRequestError::Command)
        });
        let state = std::rc::Rc::downgrade(&self.state);
        let library = library.clone();
        cx.spawn(async move |_| {
            let result = recorded.await;
            if result.is_ok()
                && let Some(registry) = state.upgrade()
            {
                super::proposals::sources_changed(&mut registry.borrow_mut(), &library);
            }
            result
        })
    }

    /// The marketplaces the Library follows.
    pub fn followed_marketplaces(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<Vec<engine::marketplace_follow::FollowedMarketplace>, SupervisorRequestError>>
    {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime::marketplace_follows::followed_marketplaces(&runtime)
                .map_err(SupervisorRequestError::Command)
        })
    }

    /// Follows or unfollows a marketplace, or records which of its plugins the user was shown.
    pub fn record_marketplace_follow(
        &self,
        library: &LibraryId,
        write: engine::marketplace_follow::MarketplaceFollowWrite,
        cx: &App,
    ) -> Task<Result<(), SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime::marketplace_follows::record_marketplace_follow(&runtime, write)
                .map_err(SupervisorRequestError::Command)
        })
    }

    /// Collects the git cache now (after a preview that installed nothing). Starts no `git`.
    pub fn collect_git_cache(&self, library: &LibraryId, git: Arc<GitSources>, cx: &App) {
        let Some(runtime) = self.registered_runtime(library) else {
            return;
        };
        cx.background_spawn(async move {
            let never = AtomicBool::new(false);
            if let Err(error) = runtime::sources::collect_cache(&runtime, &git, Caller::app(&never))
            {
                tracing::info!(%error, "could not collect the git cache");
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_failed_picks_refresh_is_tried_again_at_the_next_pass() {
        let mut catalog = CatalogRefresh::default();
        let first = Instant::now();
        assert!(catalog.begin(first));
        catalog.settle(false, first);
        assert!(
            catalog.begin(first + CHECK_TICK),
            "a failed refresh waits a day"
        );
        catalog.settle(true, first + CHECK_TICK);
        assert!(!catalog.begin(first + CHECK_TICK * 2));
        assert!(catalog.begin(first + CHECK_TICK + CATALOG_REFRESH_INTERVAL));
    }
}
