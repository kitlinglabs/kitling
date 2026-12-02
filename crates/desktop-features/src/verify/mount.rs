//! Side-effect-free shell builders shared by the presentation tests and both verify executors.
//!
//! They build the shell without preferences, update check, or account restore; the one-time app setup;
//! seeded Resource pages; and a window root that shows a scenario's route and Library.

use crate::routes::library::library_route::ResourcePageAcceptance;
use crate::shell::app_window::AppFrame;
use crate::shell::app_window::sidebar_surface_policy::SidebarSurfaceMode;
use crate::shell::desktop_shell::{KitlingDesktop, ShellStartup};
use desktop_app::navigation::Route;
use desktop_app::preferences::ThemePreference;
use domain::identifiers::ResourceId;
use gpui::{App, AppContext as _, Context, Entity, Styled as _, Window};
use gpui_component::{ActiveTheme as _, Root};
use std::path::PathBuf;

/// Why a Resource page could not be seeded.
#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    /// A generated Resource id was rejected by the domain's validation.
    #[error("seeded Resource id {id:?} is invalid: {source}")]
    InvalidId {
        id: String,
        source: domain::errors::ValidationError,
    },
    /// The Library route did not take the page as its first page.
    #[error("the Library route took the seeded page as {0:?}, not as its first page")]
    NotInitial(ResourcePageAcceptance),
    /// The sandbox's picks could not be signed for Discover's catalog.
    #[error("the sandbox's picks could not be signed: {0}")]
    Picks(#[from] domain::catalog::CatalogSignError),
}

/// Builds the shell through the side-effect-free constructor: no preference I/O, update check,
/// Library registration, or account restoration, so a test never opens the user's Library.
/// Without `data_root` the shell shows an empty loaded Library rather than the missing-folder
/// error state; with one it waits for the Library to be bound. The shell applies
/// `theme_preference` as it starts, as it would a saved preference. Setup is complete unless
/// `first_run`, which leaves it unseen so Setup opens on its first step, as a first launch does.
pub(crate) fn test_shell(
    data_root: Option<PathBuf>,
    theme_preference: ThemePreference,
    first_run: bool,
) -> impl FnOnce(&mut Window, &mut Context<KitlingDesktop>) -> KitlingDesktop {
    move |window, cx| {
        let without_library = data_root.is_none();
        let mut setup_preferences = runtime::preferences::SetupPreferences::default();
        if !first_run {
            setup_preferences.lifecycle = runtime::preferences::SetupLifecycle::Complete;
        }
        let shell = KitlingDesktop::from_startup(
            ShellStartup {
                data_root,
                fresh_library: false,
                sidebar_surface_mode: SidebarSurfaceMode::Solid,
                theme_preference,
                setup_preferences,
                setup_unfinished: false,
            },
            window,
            cx,
        );
        if without_library {
            // An empty loaded Library, not the missing-folder error page.
            shell.library.update(cx, |library, cx| {
                library.session_mut().open_mut().close();
                cx.notify();
            });
        }
        shell
    }
}

/// Initializes gpui-component once per app, with motion reduced. Entrance animations run on
/// real time, not the test clock, and a test window redraws between a click's press and
/// release: a dialog still sliding in would move out from under a simulated click whenever the
/// machine is busy, so every animation settles on its first frame instead.
pub(crate) fn init(cx: &mut App) {
    if !cx.has_global::<gpui_component::Theme>() {
        gpui_component::init(cx);
        desktop_ui::primitives::button::init(cx);
    }
    cx.set_reduce_motion(true);
}

/// The app setup a scenario window needs, shared by both executors.
///
/// It installs components with motion
/// reduced, the Kitling themes, key bindings, the sandbox's ports (credentials in memory, no
/// hosted service, no other program run: `host`, which the verify binary composes), the
/// preferences its store holds, a supervisor confined to `home` (no CLI socket, no native watch
/// loop, Harness folders only under `home`), an offline catalog, and in-window confirmations
/// ([`crate::shell::prompt`], the same ones the app installs).
///
/// # Errors
///
/// Fails when the Kitling themes cannot be installed.
pub fn prepare_app(
    host: desktop_app::host::Host,
    home: &std::path::Path,
    cx: &mut App,
) -> anyhow::Result<()> {
    // Read here, on the foreground, once per verify run: the sandbox's few small files before
    // its first frame.
    let preferences = desktop_app::preference_writer::StoredPreferences::load(&*host.preferences);
    host.install(cx);
    desktop_app::preference_writer::install(preferences, cx);
    desktop_app::supervisor::ApplicationSupervisor::install_sandboxed(cx, home);
    // The real catalog over a transport that is always offline: Discover reaches its offline
    // state instead of waiting for a service that is not there.
    desktop_app::catalog::CatalogService::install_offline(cx);
    // Drafting an eval answers fixed cases: no Claude Code runs in the sandbox.
    desktop_app::eval_drafts::EvalDrafts::install_sandbox(cx);
    // Set up evals finds Claude Code and Codex installed: no harness runs in the sandbox.
    install_eval_harnesses(EvalHarnessesSeed::Installed, cx);
    // Relative times read a fixed instant, so a frame renders the same on every day.
    cx.set_global(crate::features::relative_time::PinnedClock(
        crate::features::relative_time::VERIFY_NOW_MS,
    ));
    init(cx);
    // Confirmations render inside the window: a native alert would block an unattended run,
    // and an in-window one shows in screenshots, with named buttons a scenario act answers.
    cx.set_prompt_builder(crate::shell::prompt::render_prompt);
    desktop_ui::theme::install(cx)?;
    cx.bind_keys(crate::keymap::app_key_bindings());
    Ok(())
}

/// Which AI harnesses Set up evals finds in a frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvalHarnessesSeed {
    /// Claude Code 2.1.330 and Codex 0.98.
    Installed,
    /// Claude Code updated to 2.1.331 since the fixture's results ran, and Codex 0.98.
    Updated,
    /// None that can run evals.
    None,
}

/// Answers Set up evals' harness probe with `seed`'s harnesses, without running any.
pub fn install_eval_harnesses(seed: EvalHarnessesSeed, cx: &mut App) {
    use domain::harness::HarnessId;
    let installed = match seed {
        EvalHarnessesSeed::Installed => {
            vec![
                (HarnessId::ClaudeCode, "2.1.330"),
                (HarnessId::Codex, "0.98"),
            ]
        }
        EvalHarnessesSeed::Updated => {
            vec![
                (HarnessId::ClaudeCode, "2.1.331"),
                (HarnessId::Codex, "0.98"),
            ]
        }
        EvalHarnessesSeed::None => Vec::new(),
    };
    desktop_app::eval_harnesses::EvalHarnesses::install_fixed(installed, cx);
}

/// Whether a frame starts with evals set up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvalSetupSeed {
    /// Set up to run in Claude Code on haiku (the model the fixture's results ran on, so they
    /// aren't stale), drafted and judged on haiku.
    SetUp,
    /// Not set up: the Evals page is Set up evals.
    NotSetUp,
}

/// Stores `seed`'s Set up evals in the frame's preferences and applies it.
///
/// # Errors
///
/// Returns the store's message when the setup can't be written.
pub fn seed_eval_setup(seed: EvalSetupSeed, cx: &mut App) -> Result<(), String> {
    use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
    // A frame's home starts pristine, so the stored setup is the one this frame seeds.
    desktop_app::preference_writer::reload_eval_setup(cx);
    if seed == EvalSetupSeed::SetUp {
        let haiku = EvalModel::new("haiku").map_err(|error| error.to_string())?;
        let setup = EvalSetup::new(
            std::collections::BTreeMap::from([(domain::harness::HarnessId::ClaudeCode, haiku)]),
            EvalModel::default_drafting(),
        )
        .map_err(|error| error.to_string())?;
        // Stored now, so the CLI host and a later frame read it; applied now, because the
        // store of a scenario test keeps nothing.
        desktop_app::host::Host::get(cx)
            .preferences
            .save_eval_setup(&setup)?;
        drop(desktop_app::preference_writer::set_eval_setup_with(
            setup,
            cx,
            |_| Ok(()),
        ));
    }
    Ok(())
}

/// Loads a first Resource page of `count` Skills named `Resource <index>`.
///
/// # Errors
///
/// Returns [`SeedError`] when an id is invalid or the route does not take the page.
pub(crate) fn seed_resource_page(
    view: &KitlingDesktop,
    count: usize,
    cx: &mut App,
) -> Result<(), SeedError> {
    seed_resource_page_with(view, count, |_| {}, cx)
}

/// [`seed_resource_page`], letting `edit` adjust each entry.
///
/// # Errors
///
/// Returns [`SeedError`] when an id is invalid or the route does not take the page.
pub(crate) fn seed_resource_page_with(
    view: &KitlingDesktop,
    count: usize,
    edit: impl Fn(&mut engine::read_models::ResourceListEntry),
    cx: &mut App,
) -> Result<(), SeedError> {
    view.library_route.update(cx, |route, cx| {
        let request = route.page_request(cx);
        let request = route.start_initial_resource_page_request(request);
        let mut page = engine::read_models::ResourcePage::empty(
            engine::ids::LibraryId::from_u128(1),
            engine::ids::Generation::default(),
            &request,
        );
        page.total_count = count;
        page.kind_counts = [count, 0, 0, 0];
        page.entries = (0..count)
            .map(|index| {
                let id = format!("resource-{index}");
                let slug =
                    domain::identifiers::ResourceSlug::try_new(id.clone()).map_err(|source| {
                        SeedError::InvalidId {
                            id: id.clone(),
                            source,
                        }
                    })?;
                let mut entry = engine::read_models::ResourceListEntry {
                    id: ResourceId::try_from(id.clone())
                        .map_err(|source| SeedError::InvalidId { id, source })?,
                    slug,
                    name: format!("Resource {index}"),
                    description: String::new(),
                    kind: domain::resource::ResourceKind::Skill,
                    file_count: 1,
                    source_count: 0,
                    tags: Vec::new(),
                    available_harnesses: Vec::new(),
                    plugin_harnesses: Vec::new(),
                    harness_source_status: None,
                    harness_installation_status: None,
                    insights: engine::insights::activity::ResourceInsightSummary::empty(
                        request.activity_window,
                    ),
                    head: None,
                    off: false,
                    origin_summary: None,
                    edited_in: None,
                    waiting_edit: None,
                };
                edit(&mut entry);
                Ok(entry)
            })
            .collect::<Result<_, SeedError>>()?;
        match route.accept_library_page(std::sync::Arc::new(page)) {
            ResourcePageAcceptance::Initial => Ok(()),
            other => Err(SeedError::NotInitial(other)),
        }
    })
}

/// Which Library a mounted shell shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MountLibrary {
    /// No Library is open; the Resources page holds `resources` loaded Skills that no runtime
    /// backs (zero leaves it empty).
    Unbacked { resources: usize },
    /// The Library at this folder, registered through the installed supervisor (see
    /// [`desktop_app::supervisor::ApplicationSupervisor::install_sandboxed`]).
    Opened(PathBuf),
}

/// What a mounted window shows before its first draw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountPlan {
    /// The route the shell opens on.
    pub route: Route,
    /// The Library the shell shows.
    pub library: MountLibrary,
    /// The appearance the shell applies as it starts, as a saved preference would.
    pub theme: ThemePreference,
    /// What the frame's Library reads answer instead, whatever the seed.
    pub faults: Vec<desktop_app::verify_faults::ReadFault>,
    /// Discover's catalog lists the sandbox's picks instead of the bundled catalog's.
    pub picks: bool,
    /// The Project whose page the shell opens on, once its Library is registered.
    pub project: Option<String>,
}

/// Builds a window root composed as the app composes its main window around a shell that
/// shows `plan`.
///
/// The root is `Root` over the app frame with its dialog, sheet, and notification layers.
/// The plan's read faults and catalog replace any earlier frame's before anything reads. Seeding and
/// Library registration start inside the window's build, before its first effects
/// flush, as the presentation tests' `mount` does; if seeding fails, the root is still returned
/// (the window must have one) with the error beside it. On [`Route::Setup`] the shell starts as
/// a first run, so Setup opens on its first step; every other route starts with setup complete.
pub fn app_root(
    plan: &MountPlan,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<Root>, Entity<KitlingDesktop>, Result<(), SeedError>) {
    desktop_app::verify_faults::VerifyFaults::install(cx, &plan.faults);
    // Each frame installs its own catalog, so one frame's picks never reach the next.
    let catalog = if plan.picks {
        desktop_app::catalog::CatalogService::install_offline_with_picks(cx)
            .map_err(SeedError::from)
    } else {
        desktop_app::catalog::CatalogService::install_offline(cx);
        Ok(())
    };
    let data_root = match &plan.library {
        MountLibrary::Unbacked { .. } => None,
        MountLibrary::Opened(root) => Some(root.clone()),
    };
    let shell =
        cx.new(|cx| test_shell(data_root, plan.theme, plan.route == Route::Setup)(window, cx));
    crate::shell::editor_lifecycle::register_window(&shell, window, cx);
    let shown = shell.update(cx, |view, cx| {
        match plan.library {
            MountLibrary::Unbacked { resources } if resources > 0 => {
                seed_resource_page(view, resources, cx)?;
            }
            MountLibrary::Unbacked { .. } => {}
            MountLibrary::Opened(_) => view
                .library
                .update(cx, |library, cx| library.start_library_watcher(window, cx)),
        }
        if view.route(cx) != plan.route {
            view.set_route(plan.route, window, cx);
        }
        if let Some(project_id) = &plan.project {
            view.show_project(project_id.clone(), window, cx);
        }
        Ok(())
    });
    let frame = cx.new(|cx| AppFrame::new(shell.clone(), cx));
    // As a window the app opens: the first since an update shows What's new.
    crate::routes::settings::whats_new::show_after_update(window, cx);
    let root = cx.new(|cx| {
        let background = SidebarSurfaceMode::Solid.background(cx.theme().background);
        Root::new(frame, window, cx).bg(background)
    });
    (root, shell, catalog.and(shown))
}

/// Opens `url` in `shell` as the app opens a URL the system hands it.
///
/// An approval link shows where its decision is made once the Library is read, a Discover link
/// shows its entry's page once the directory is read, and anything else is dropped.
pub fn open_url(shell: &Entity<KitlingDesktop>, url: String, window: &mut Window, cx: &mut App) {
    use crate::shell::approval_links::{AppLink, app_links};
    for link in app_links(vec![url]) {
        if let AppLink::SharedSkill(path) = link {
            // The sheet is a dialog, which needs the window's root in place: after this mount.
            let library = shell.read(cx).library.clone();
            window.defer(cx, move |window, cx| {
                library.update(cx, |library, cx| {
                    library.open_archive_sheet(&path, window, cx);
                });
            });
            continue;
        }
        shell.update(cx, |shell, cx| match link {
            AppLink::Approval(link) => shell.open_approval_link(link, window, cx),
            AppLink::Discover(link) => shell.open_discover_link(link, window, cx),
            AppLink::SharedSkill(_) => {}
        });
    }
}

/// The stand-in agent run [`hold_agent_eval_run`] holds the eval lane with, for the frame.
#[derive(Default)]
struct HeldAgentRun(Option<runtime::scheduling::eval_lane::EvalAdmission>);

impl gpui::Global for HeldAgentRun {}

/// Holds the eval lane of `shell`'s Library, once registered, with a stand-in agent run.
///
/// The run is Claude Code's on `resource_id` (Commit Message's eval), at trial 3 of 12 in
/// Codex. Nothing runs: the app follows the lane as it follows any agent's run.
/// [`release_library`] frees it.
pub fn hold_agent_eval_run(shell: &Entity<KitlingDesktop>, resource_id: ResourceId, cx: &mut App) {
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    let library = shell.read(cx).library.clone();
    let hold = move |handle: &desktop_app::supervisor::LibraryRequestHandle, cx: &mut App| {
        if cx
            .try_global::<HeldAgentRun>()
            .is_some_and(|held| held.0.is_some())
        {
            return;
        }
        let (Ok(run_id), Ok(case_id)) = (
            domain::eval_run::EvalRunId::try_new("seeded-agent-run"),
            domain::eval_suite::CaseId::try_new("follows-conventional-commits"),
        ) else {
            return;
        };
        let label = runtime::scheduling::eval_lane::RunLabel {
            started_by: Some("agent:claude-code".to_owned()),
            skill: "commit-message".to_owned(),
            resource_id: Some(resource_id.clone()),
        };
        let admission = handle.hold_eval_lane(run_id, label);
        if let Some(admission) = &admission {
            admission.reached((3, 12), domain::harness::HarnessId::Codex, &case_id);
        }
        cx.set_global(HeldAgentRun(admission));
    };
    if let Some(handle) = library.read(cx).request_handle() {
        hold(&handle, cx);
        return;
    }
    cx.subscribe(&library, move |_, event, cx| {
        if let LibrarySessionEvent::Attached(handle) = event {
            hold(handle, cx);
        }
    })
    .detach();
}

/// Where the person's run [`show_eval_run`] shows goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeededRunHarnesses {
    /// Claude Code on haiku: 3 of 6 trials.
    ClaudeCode,
    /// Claude Code on haiku and Codex on gpt-5 side by side: 5 of 12 trials.
    ClaudeCodeAndCodex,
}

/// How the person's run [`show_eval_run`] shows stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SeededRunState {
    /// It goes.
    Going,
    /// Claude Code hit its usage limit a minute before the pinned clock; the run resumes half
    /// an hour after it (E7).
    PausedOnLimit,
    /// A quick check of another skill (`resource_id`) waits behind it (E5, E8).
    Queuing { resource_id: ResourceId },
    /// It goes as the automatic run after a save, checking the version saved (E11).
    CheckingSave,
    /// It goes as the automatic run before an update applies, checking the update (E12).
    CheckingUpdate,
    /// The update's check was stopped: nothing runs, and the update waits for the person.
    CheckStopped,
}

impl SeededRunState {
    /// What started the run.
    const fn trigger(&self) -> domain::eval_run::EvalTrigger {
        match self {
            Self::Going | Self::PausedOnLimit | Self::Queuing { .. } => {
                domain::eval_run::EvalTrigger::Manual
            }
            Self::CheckingSave => domain::eval_run::EvalTrigger::OnSave,
            Self::CheckingUpdate | Self::CheckStopped => {
                domain::eval_run::EvalTrigger::BeforeUpdate
            }
        }
    }
}

/// The stand-in admission [`show_eval_run`] holds the eval lane with, for the frame.
#[derive(Default)]
struct HeldPersonRun(Option<runtime::scheduling::eval_lane::EvalAdmission>);

impl gpui::Global for HeldPersonRun {}

/// Shows the person's own Standard run of `resource_id` (Commit Message) going in `harnesses`.
///
/// Shown once `shell`'s Library is registered: started four minutes before the pinned clock,
/// with trials landed and one case failing with its steps and tokens, standing as `state` says.
/// The lane is held so nothing else starts; nothing runs.
pub fn show_eval_run(
    shell: &Entity<KitlingDesktop>,
    resource_id: ResourceId,
    head: domain::identifiers::RevisionId,
    harnesses: SeededRunHarnesses,
    state: SeededRunState,
    cx: &mut App,
) {
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    let library = shell.read(cx).library.clone();
    let show = move |handle: &desktop_app::supervisor::LibraryRequestHandle, cx: &mut App| {
        if cx
            .try_global::<HeldPersonRun>()
            .is_some_and(|held| held.0.is_some())
        {
            return;
        }
        if state == SeededRunState::CheckStopped {
            let runs = desktop_app::eval_runs::EvalRuns::for_library(handle, cx);
            runs.update(cx, |runs, cx| runs.show_check_stopped(&resource_id, cx));
            return;
        }
        let Ok(run_id) = domain::eval_run::EvalRunId::try_new("seeded-person-run") else {
            return;
        };
        let Some(live) = seeded_live_run(&head, harnesses) else {
            return;
        };
        let label = runtime::scheduling::eval_lane::RunLabel {
            started_by: None,
            skill: "commit-message".to_owned(),
            resource_id: Some(resource_id.clone()),
        };
        let admission = handle.hold_eval_lane(run_id.clone(), label);
        cx.set_global(HeldPersonRun(admission));
        let runs = desktop_app::eval_runs::EvalRuns::for_library(handle, cx);
        runs.update(cx, |runs, cx| {
            runs.show_run(resource_id.clone(), run_id, live, state.trigger(), cx);
            match &state {
                SeededRunState::Going
                | SeededRunState::CheckingSave
                | SeededRunState::CheckingUpdate
                | SeededRunState::CheckStopped => {}
                SeededRunState::PausedOnLimit => {
                    let now = crate::features::relative_time::VERIFY_NOW_MS;
                    runs.show_paused(
                        Some(engine::eval_run::RunPause::UsageLimit {
                            harness: domain::harness::HarnessId::ClaudeCode,
                            resumes_at_ms: now + 30 * 60_000,
                        }),
                        now - 60_000,
                        cx,
                    );
                }
                SeededRunState::Queuing {
                    resource_id: queued,
                } => {
                    if let Ok(queued_run) =
                        domain::eval_run::EvalRunId::try_new("seeded-queued-run")
                    {
                        runs.show_queued(queued.clone(), queued_run, seeded_quick_check(), cx);
                    }
                }
            }
        });
    };
    if let Some(handle) = library.read(cx).request_handle() {
        show(&handle, cx);
        return;
    }
    cx.subscribe(&library, move |_, event, cx| {
        if let LibrarySessionEvent::Attached(handle) = event {
            show(handle, cx);
        }
    })
    .detach();
}

/// The quick check [`SeededRunState::Queuing`] queues: one trial of each of four tasks in
/// Claude Code on haiku, as planned before it starts.
fn seeded_quick_check() -> desktop_app::eval_runs::LiveRun {
    use engine::eval_estimate::{Parallelism, PlannedGroup, PlannedWork, TrialStats};
    let mut live = desktop_app::eval_runs::LiveRun::new(
        engine::eval_run::RunDepth::QuickCheck,
        Parallelism::ONE_PER_HARNESS,
        TrialStats::default(),
    );
    live.first_pass = Some(PlannedWork {
        groups: vec![PlannedGroup {
            harness: domain::harness::HarnessId::ClaudeCode,
            model: Some("haiku".to_owned()),
            kind: domain::eval_suite::TrialKind::Task,
            trials: 4,
            judge_calls: 0,
        }],
        confirm_up_to: 0,
    });
    live
}

/// The run [`show_eval_run`] shows: Commit Message's three cases, two trials each per harness,
/// started four minutes before the verify clock.
fn seeded_live_run(
    head: &domain::identifiers::RevisionId,
    harnesses: SeededRunHarnesses,
) -> Option<desktop_app::eval_runs::LiveRun> {
    use domain::eval_result::{Arm, GraderFailure, TrialOutcome};
    use domain::eval_suite::{CaseId, TrialKind};
    use domain::harness::HarnessId;
    use engine::eval_estimate::{Parallelism, PlannedGroup, PlannedWork, TrialStats};
    use engine::eval_run::{RunDepth, RunPass};
    use runtime::evals::FinishedTrial;

    let on = match harnesses {
        SeededRunHarnesses::ClaudeCode => vec![(HarnessId::ClaudeCode, "haiku")],
        SeededRunHarnesses::ClaudeCodeAndCodex => vec![
            (HarnessId::ClaudeCode, "haiku"),
            (HarnessId::Codex, "gpt-5"),
        ],
    };
    let groups = on
        .iter()
        .flat_map(|(harness, model)| {
            [(TrialKind::ShouldNotLoad, 2), (TrialKind::Task, 4)].map(|(kind, trials)| {
                PlannedGroup {
                    harness: *harness,
                    model: Some((*model).to_owned()),
                    kind,
                    trials,
                    judge_calls: 0,
                }
            })
        })
        .collect();
    let ended = |harness, case: &str, kind, outcome, tokens, steps| {
        CaseId::try_new(case).ok().map(|case_id| FinishedTrial {
            arm: Arm::Revision(head.clone()),
            harness,
            case_id,
            trial_no: 1,
            kind,
            outcome,
            tokens: Some(tokens),
            duration_ms: 50_000,
            steps,
        })
    };
    let failed = || TrialOutcome::Fail {
        failed: vec![GraderFailure {
            check: "the subject follows Conventional Commits".to_owned(),
            observed: "the subject has no type prefix".to_owned(),
        }],
    };
    let mut finished = Vec::new();
    for (harness, _) in &on {
        finished.push(ended(
            *harness,
            "skips-a-css-question",
            TrialKind::ShouldNotLoad,
            TrialOutcome::Pass,
            4_000,
            Vec::new(),
        )?);
        finished.push(ended(
            *harness,
            "follows-conventional-commits",
            TrialKind::Task,
            failed(),
            12_000,
            seeded_failing_steps(),
        )?);
    }
    finished.insert(
        1,
        ended(
            HarnessId::ClaudeCode,
            "writes-from-staged-changes",
            TrialKind::Task,
            TrialOutcome::Pass,
            9_000,
            Vec::new(),
        )?,
    );
    let mut live = desktop_app::eval_runs::LiveRun::new(
        RunDepth::Standard,
        Parallelism::ONE_PER_HARNESS,
        TrialStats::default(),
    );
    live.started_at_ms = Some(crate::features::relative_time::VERIFY_NOW_MS - 4 * 60_000);
    live.planned = PlannedWork {
        groups,
        confirm_up_to: 0,
    };
    live.pass = Some((RunPass::First, 3));
    live.finished = finished;
    Some(live)
}

/// The steps of the seeded run's failing try: the skill loaded, a command, and the reply.
fn seeded_failing_steps() -> Vec<engine::eval_trial::TryStep> {
    use domain::eval_run::TryStepKind;
    use engine::eval_trial::TryStep;
    vec![
        TryStep {
            exit_code: None,
            kind: TryStepKind::SkillLoaded,
            text: "commit-message".to_owned(),
        },
        TryStep {
            exit_code: Some(0),
            kind: TryStepKind::Command,
            text: "git diff --staged".to_owned(),
        },
        TryStep {
            exit_code: None,
            kind: TryStepKind::Reply,
            text: "Update the parser to read empty lines".to_owned(),
        },
    ]
}

/// Reads the harnesses' plugins once the Library `shell` shows is open, as opening Settings
/// from another page does: a frame that opens on Settings came from no other page.
pub fn read_harness_plugins(shell: &Entity<KitlingDesktop>, window: &mut Window, cx: &mut App) {
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    let library = shell.read(cx).library.clone();
    if library.read(cx).request_handle().is_some() {
        library.update(cx, |library, cx| {
            library.read_harness_plugins(None, window, cx);
        });
        return;
    }
    window
        .subscribe(&library, cx, |library, event, window, cx| {
            if let LibrarySessionEvent::Attached(_) = event {
                library.update(cx, |library, cx| {
                    library.read_harness_plugins(None, window, cx);
                });
            }
        })
        .detach();
}

/// Ends a move into Kitling that replaced the person's own skill, once `shell`'s Library attaches.
///
/// The skill `resource_id` (`name`) went from version `before` to `installed`; the end is said
/// on Setup's Move into Kitling row, or in the summary sheet when `sheet`. The sandbox has no
/// git, so the queue's end is set directly; Undo replace really puts `before` back.
pub fn show_finished_move(
    shell: &Entity<KitlingDesktop>,
    resource_id: ResourceId,
    name: String,
    (before, installed): (
        domain::identifiers::RevisionId,
        domain::identifiers::RevisionId,
    ),
    sheet: bool,
    window: &mut Window,
    cx: &mut App,
) {
    use crate::routes::library::harness_plugins::SummaryPlace;
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    use crate::routes::library::library_session_controller::one_click::Replaced;
    let replaced = Replaced {
        resource_id,
        name,
        before: Some(before),
        installed: Some(installed),
    };
    let place = if sheet {
        SummaryPlace::Sheet
    } else {
        SummaryPlace::InPlace
    };
    let library = shell.read(cx).library.clone();
    // Said in place, the end is the row's own state: no attached Library is needed until Undo
    // replace is clicked.
    if place == SummaryPlace::InPlace || library.read(cx).request_handle().is_some() {
        library.update(cx, |library, cx| {
            library.show_finished_move(replaced, place, window, cx);
        });
        return;
    }
    let mut pending = Some(replaced);
    window
        .subscribe(&library, cx, move |library, event, window, cx| {
            if let LibrarySessionEvent::Attached(_) = event
                && let Some(replaced) = pending.take()
            {
                library.update(cx, |library, cx| {
                    library.show_finished_move(replaced, place, window, cx);
                });
            }
        })
        .detach();
}

/// Opens the one review of a move of eight plugins into Kitling (`show_batched_review` on the
/// Library session) once the Library is attached.
///
/// Waiting for the attach keeps it from closing the sheet. The sandbox has no git, so the
/// plugins are read as samples.
pub fn show_batched_review(shell: &Entity<KitlingDesktop>, window: &mut Window, cx: &mut App) {
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    let library = shell.read(cx).library.clone();
    if library.read(cx).request_handle().is_some() {
        library.update(cx, |library, cx| library.show_batched_review(window, cx));
        return;
    }
    let mut pending = true;
    window
        .subscribe(&library, cx, move |library, event, window, cx| {
            if let LibrarySessionEvent::Attached(_) = event
                && std::mem::take(&mut pending)
            {
                library.update(cx, |library, cx| library.show_batched_review(window, cx));
            }
        })
        .detach();
}

/// Holds a move of 19 plugins into Kitling at the read of its seventh (`show_reading_move` on
/// the Library session) once the Library is attached, with its review sheet open when `sheet`.
///
/// Waiting for the attach keeps it from closing the sheet. The sandbox has no git, so the read
/// is held rather than run.
pub fn show_reading_move(
    shell: &Entity<KitlingDesktop>,
    sheet: bool,
    window: &mut Window,
    cx: &mut App,
) {
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    let library = shell.read(cx).library.clone();
    if library.read(cx).request_handle().is_some() {
        library.update(cx, |library, cx| {
            library.show_reading_move(sheet, window, cx);
        });
        return;
    }
    let mut pending = true;
    window
        .subscribe(&library, cx, move |library, event, window, cx| {
            if let LibrarySessionEvent::Attached(_) = event
                && std::mem::take(&mut pending)
            {
                library.update(cx, |library, cx| {
                    library.show_reading_move(sheet, window, cx);
                });
            }
        })
        .detach();
}

/// Stops the process-owned registration of the Library `shell` shows, as switching Library
/// does.
///
/// Closing a window alone keeps it registered (the app keeps serving it), and a copy of
/// the same Library (the next scenario's) is refused while the original is registered.
pub fn release_library(shell: &Entity<KitlingDesktop>, cx: &mut App) {
    // A held run frees the lane first.
    if cx.has_global::<HeldAgentRun>() {
        cx.remove_global::<HeldAgentRun>();
    }
    if cx.has_global::<HeldPersonRun>() {
        cx.remove_global::<HeldPersonRun>();
    }
    let library = shell.read(cx).library.clone();
    library.update(cx, |library, _| library.session_mut().switch_library());
}

/// What the verify sandbox shows in place of the CLI socket's path in Settings › About. Never
/// set in the app.
///
/// The real path names the run's sandbox (hashed into the socket's name) and this Mac's
/// temporary folder, so showing it would make every About screenshot differ.
pub struct ShownSocketPath(pub &'static str);

impl gpui::Global for ShownSocketPath {}

#[cfg(test)]
#[path = "mount_tests.rs"]
mod tests;
