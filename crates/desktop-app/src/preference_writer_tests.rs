use super::*;
use gpui::TestAppContext;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn dark() -> PreferenceKind {
    PreferenceKind::Appearance(AppearancePreferences {
        theme: ThemePreference::Dark,
        ..AppearancePreferences::default()
    })
}

fn recorder<T: Send + 'static>(
    saved: &Arc<Mutex<Vec<T>>>,
    answer: Result<(), String>,
) -> impl FnOnce(T) -> Result<(), String> + Send + 'static {
    let saved = Arc::clone(saved);
    move |value| {
        saved.lock().map_err(|error| error.to_string())?.push(value);
        answer
    }
}

fn taken<T: Clone>(saved: &Arc<Mutex<Vec<T>>>) -> Vec<T> {
    saved
        .lock()
        .unwrap_or_else(|error| panic!("saved: {error}"))
        .clone()
}

#[test]
fn setup_writes_start_from_what_is_applied() {
    let applied = SetupPreferences::default();
    let mut next = applied;
    next.set_automatic_source_checks(false);
    let (held, result) = persist_setup(applied, next, |_| Ok(()), |_| panic!("login is unrelated"));
    assert_eq!(result, Ok(()));
    assert_eq!(held, next);
    let mut completed = held;
    completed.mark_completed();
    let (retained, result) = persist_setup(
        held,
        completed,
        |_| Err("disk full".into()),
        |_| panic!("login is unrelated"),
    );
    assert_eq!(result, Err(PreferenceError::Save("disk full".into())));
    assert_eq!(retained, held);
}

#[test]
fn login_save_failure_rolls_back_and_reports_failed_rollback_truthfully() {
    let applied = SetupPreferences::default();
    let mut next = applied;
    next.set_launch_at_login(true);
    let mut changes = Vec::new();
    let (retained, result) = persist_setup(
        applied,
        next,
        |_| Err("disk full".into()),
        |enabled| {
            changes.push(enabled);
            Ok(())
        },
    );
    assert_eq!(changes, [true, false]);
    assert_eq!(retained, applied);
    assert_eq!(result, Err(PreferenceError::Save("disk full".into())));
    let (retained, result) = persist_setup(
        applied,
        next,
        |_| Err("disk full".into()),
        |enabled| {
            if enabled {
                Ok(())
            } else {
                Err("permission denied".into())
            }
        },
    );
    assert!(retained.launch_at_login);
    assert_eq!(
        result,
        Err(PreferenceError::LoginRollback {
            save: "disk full".into(),
            rollback: "permission denied".into(),
        })
    );
}

#[gpui::test]
fn shutdown_drain_waits_for_pending_preference_failures(cx: &mut TestAppContext) {
    let (wait, result) = cx.update(|cx| {
        crate::shutdown::ShutdownDrain::install(cx);
        let (_, result) = save(cx, dark(), || {
            Err(PreferenceError::Save(
                "final preference write failed".to_owned(),
            ))
        });
        let wait =
            crate::shutdown::prepare_wait(cx).unwrap_or_else(|| panic!("missing shutdown wait"));
        (wait, result)
    });
    cx.quit();
    assert_eq!(
        cx.foreground_executor().block_test(result),
        Err(PreferenceError::Save(
            "final preference write failed".to_owned()
        ))
    );
    cx.foreground_executor().block_test(wait.wait());
}

#[gpui::test]
fn a_newer_write_replaces_a_waiting_one_of_the_same_preference(cx: &mut TestAppContext) {
    let values = Arc::new(Mutex::new(Vec::new()));
    let results = cx.update(|cx| {
        (0..40)
            .map(|value| {
                let record = recorder(&values, Ok(()));
                save(cx, dark(), move || {
                    record(value).map_err(PreferenceError::Save)
                })
                .1
            })
            .collect::<Vec<_>>()
    });
    cx.run_until_parked();
    assert_eq!(taken(&values), [39]);
    for result in results {
        assert_eq!(cx.foreground_executor().block_test(result), Ok(()));
    }
}

#[gpui::test]
fn failed_write_does_not_block_another_preference(cx: &mut TestAppContext) {
    let (_, failed) = cx.update(|cx| {
        save(cx, dark(), || {
            Err(PreferenceError::Save("disk unavailable".to_owned()))
        })
    });
    let (_, next) = cx.update(|cx| {
        save(
            cx,
            PreferenceKind::AgentWrites(AgentWritePolicy::On),
            || Ok(()),
        )
    });
    cx.run_until_parked();
    assert_eq!(
        cx.foreground_executor().block_test(failed),
        Err(PreferenceError::Save("disk unavailable".to_owned()))
    );
    assert_eq!(cx.foreground_executor().block_test(next), Ok(()));
}

#[gpui::test]
fn admission_supersedes_only_the_same_preference(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let (old, _) = save(cx, dark(), || Ok(()));
        let (agent_writes, _) = save(
            cx,
            PreferenceKind::AgentWrites(AgentWritePolicy::On),
            || Ok(()),
        );
        assert!(is_current(old, cx));
        let (new, _) = save(cx, dark(), || Ok(()));
        assert!(!is_current(old, cx));
        assert!(is_current(new, cx));
        assert!(is_current(agent_writes, cx));
    });
}

#[gpui::test]
fn setup_changes_apply_at_once_and_a_failed_write_restores_the_previous_value(
    cx: &mut TestAppContext,
) {
    let (previous, saved) = cx.update(|cx| {
        let (previous, _) = load_setup(cx);
        let saved = change_setup_with(
            SetupPreferenceChange::AutomaticSourceChecks(!previous.automatic_source_checks),
            cx,
            |_| Err("disk full".into()),
            |_| panic!("login is unrelated"),
        );
        // The desired value is visible before the background write settles.
        let mut desired = previous;
        desired.set_automatic_source_checks(!previous.automatic_source_checks);
        assert_eq!(load_setup(cx), (desired, None));
        (previous, saved)
    });
    cx.run_until_parked();
    assert_eq!(
        cx.foreground_executor().block_test(saved),
        Err(PreferenceError::Save("disk full".into()))
    );
    cx.update(|cx| {
        assert_eq!(
            load_setup(cx),
            (previous, Some(PreferenceError::Save("disk full".into())))
        );
    });
}

#[gpui::test]
fn a_dropped_setup_change_still_settles(cx: &mut TestAppContext) {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let previous = cx.update(|cx| {
        let (previous, _) = load_setup(cx);
        drop(change_setup_with(
            SetupPreferenceChange::AutomaticSourceChecks(!previous.automatic_source_checks),
            cx,
            recorder(&saved, Err("disk full".into())),
            |_| panic!("login is unrelated"),
        ));
        previous
    });
    cx.run_until_parked();
    assert_eq!(taken(&saved).len(), 1, "the write ran without its caller");
    cx.update(|cx| {
        assert_eq!(
            load_setup(cx),
            (previous, Some(PreferenceError::Save("disk full".into())))
        );
    });
}

fn eval_setup() -> EvalSetup {
    use runtime::preferences::eval_setup::EvalModel;
    let model =
        |name: &str| EvalModel::new(name).unwrap_or_else(|error| panic!("model {name}: {error}"));
    EvalSetup::new(
        std::collections::BTreeMap::from([(
            domain::harness::HarnessId::ClaudeCode,
            model("sonnet"),
        )]),
        model("haiku"),
    )
    .unwrap_or_else(|error| panic!("setup: {error}"))
}

#[gpui::test]
fn saving_eval_setup_applies_at_once_and_persists_it(cx: &mut TestAppContext) {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let written = cx.update(|cx| {
        assert!(!evals_set_up(cx));
        assert_eq!(current_eval_setup(cx), (None, None));
        let record = recorder(&saved, Ok(()));
        let written = set_eval_setup_with(eval_setup(), cx, move |setup| record(setup.clone()));
        assert!(evals_set_up(cx));
        assert_eq!(current_eval_setup(cx), (Some(eval_setup()), None));
        written
    });
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(written), Ok(()));
    assert_eq!(taken(&saved), [eval_setup()]);
}

#[gpui::test]
fn a_failed_eval_setup_write_keeps_the_setup_and_reports_it(cx: &mut TestAppContext) {
    let written =
        cx.update(|cx| set_eval_setup_with(eval_setup(), cx, |_| Err("disk full".into())));
    cx.run_until_parked();
    assert_eq!(
        cx.foreground_executor().block_test(written),
        Err(PreferenceError::Save("disk full".into()))
    );
    cx.update(|cx| {
        assert!(evals_set_up(cx));
        assert_eq!(
            current_eval_setup(cx),
            (
                Some(eval_setup()),
                Some(PreferenceError::Save("disk full".into()))
            )
        );
    });
}

#[gpui::test]
fn setup_changes_queued_together_persist_once_and_reach_the_supervisor(cx: &mut TestAppContext) {
    let saved = Arc::new(Mutex::new(Vec::new()));
    cx.update(|cx| {
        crate::supervisor::ApplicationSupervisor::install_for_test(cx);
        assert!(load_setup(cx).0.automatic_source_checks);
        for change in [
            SetupPreferenceChange::AutomaticSourceChecks(false),
            SetupPreferenceChange::Completed,
        ] {
            drop(change_setup_with(
                change,
                cx,
                recorder(&saved, Ok(())),
                |_| panic!("login is unrelated"),
            ));
        }
    });
    cx.run_until_parked();
    let saved = taken(&saved);
    assert_eq!(saved.len(), 1);
    assert!(!saved[0].automatic_source_checks);
    assert!(saved[0].is_completed());
    cx.update(|cx| {
        assert!(
            !cx.global::<crate::supervisor::ApplicationSupervisor>()
                .handle()
                .automatic_source_checks_for_test(),
            "the supervisor still checks sources the saved preferences turned off"
        );
    });
}

#[gpui::test]
fn a_replacing_setup_write_leaves_the_login_item_as_last_asked(cx: &mut TestAppContext) {
    let login = Arc::new(Mutex::new(Vec::new()));
    let saved = Arc::new(Mutex::new(Vec::new()));
    let queue = |changes: [SetupPreferenceChange; 2], cx: &mut TestAppContext| {
        cx.update(|cx| {
            for change in changes {
                let login = Arc::clone(&login);
                drop(change_setup_with(
                    change,
                    cx,
                    recorder(&saved, Ok(())),
                    move |enabled| {
                        login
                            .lock()
                            .map_err(|error| error.to_string())?
                            .push(enabled);
                        Ok(())
                    },
                ));
            }
        });
        cx.run_until_parked();
    };
    // On, then off again before either was written: the login item is never touched.
    queue(
        [
            SetupPreferenceChange::LaunchAtLogin(true),
            SetupPreferenceChange::LaunchAtLogin(false),
        ],
        cx,
    );
    assert_eq!(taken(&login), Vec::<bool>::new());
    // On, then another change: the one write still turns the login item on.
    queue(
        [
            SetupPreferenceChange::LaunchAtLogin(true),
            SetupPreferenceChange::Completed,
        ],
        cx,
    );
    assert_eq!(taken(&login), [true]);
    let saved = taken(&saved);
    assert_eq!(saved.len(), 2);
    assert!(!saved[0].launch_at_login);
    assert!(saved[1].launch_at_login && saved[1].is_completed());
}

#[gpui::test]
fn a_failed_change_carried_by_a_later_write_reaches_the_supervisor(cx: &mut TestAppContext) {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicBool::new(false));
    cx.update(|cx| {
        crate::supervisor::ApplicationSupervisor::install_for_test(cx);
        assert!(load_setup(cx).0.automatic_source_checks);
        let started = Arc::clone(&started);
        drop(change_setup_with(
            SetupPreferenceChange::AutomaticSourceChecks(false),
            cx,
            move |_| {
                started.store(true, Ordering::SeqCst);
                Err("disk busy".to_owned())
            },
            |_| panic!("login is unrelated"),
        ));
    });
    // Run only until A's write has run: its failure has not reached the foreground yet.
    while !started.load(Ordering::SeqCst) {
        assert!(cx.executor().tick(), "A's write never ran");
    }
    cx.update(|cx| {
        drop(change_setup_with(
            SetupPreferenceChange::Completed,
            cx,
            recorder(&saved, Ok(())),
            |_| panic!("login is unrelated"),
        ));
    });
    cx.run_until_parked();
    let saved = taken(&saved);
    assert_eq!(saved.len(), 1);
    assert!(!saved[0].automatic_source_checks, "B persisted A's change");
    cx.update(|cx| {
        assert!(
            !cx.global::<crate::supervisor::ApplicationSupervisor>()
                .handle()
                .automatic_source_checks_for_test(),
            "the supervisor still checks sources the saved preferences turned off"
        );
    });
}

#[gpui::test]
fn desired_value_and_failure_survive_the_originating_window(cx: &mut TestAppContext) {
    cx.update(|cx| {
        drop(save(cx, dark(), || {
            Err(PreferenceError::Save("disk unavailable".into()))
        }));
        assert_eq!(theme(cx), Some((ThemePreference::Dark, None)));
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            theme(cx),
            Some((
                ThemePreference::Dark,
                Some(PreferenceError::Save("disk unavailable".into()))
            ))
        );
    });
}

/// A store that keeps the dismissed folders and the What's new version seen in memory,
/// counts the times any preference is read, and otherwise stores the defaults.
#[derive(Default)]
struct DismissalStore {
    dismissed: Mutex<Vec<PathBuf>>,
    whats_new_seen: Mutex<Option<String>>,
    loads: AtomicUsize,
}

impl DismissalStore {
    fn loaded(&self) {
        self.loads.fetch_add(1, Ordering::SeqCst);
    }
}

impl PreferenceStore for DismissalStore {
    fn load_appearance(&self) -> (AppearancePreferences, Option<String>) {
        self.loaded();
        (
            AppearancePreferences {
                theme: ThemePreference::Light,
                ..AppearancePreferences::default()
            },
            None,
        )
    }
    fn save_appearance(&self, _: AppearancePreferences) -> Result<(), String> {
        Ok(())
    }
    fn load_agent_write_policy(&self) -> AgentWritePolicy {
        self.loaded();
        AgentWritePolicy::default()
    }
    fn save_agent_write_policy(&self, _: AgentWritePolicy) -> Result<(), String> {
        Ok(())
    }
    fn load_agent_eval_settings(&self) -> AgentEvalSettings {
        self.loaded();
        AgentEvalSettings::default()
    }
    fn save_agent_eval_settings(&self, _: AgentEvalSettings) -> Result<(), String> {
        Ok(())
    }
    fn load_eval_setup(&self) -> Option<EvalSetup> {
        self.loaded();
        None
    }
    fn save_eval_setup(&self, _: &EvalSetup) -> Result<(), String> {
        Ok(())
    }
    fn load_daily_update_checks(&self) -> bool {
        self.loaded();
        false
    }
    fn save_daily_update_checks(&self, _: bool) -> Result<(), String> {
        Ok(())
    }
    fn load_setup(&self) -> (SetupPreferences, Option<String>) {
        self.loaded();
        (SetupPreferences::default(), None)
    }
    fn save_setup(&self, _: SetupPreferences) -> Result<(), String> {
        Ok(())
    }
    fn load_dismissed_project_suggestions(&self) -> Vec<PathBuf> {
        self.loaded();
        self.dismissed
            .lock()
            .unwrap_or_else(|error| panic!("dismissed: {error}"))
            .clone()
    }
    fn save_dismissed_project_suggestions(&self, paths: &[PathBuf]) -> Result<(), String> {
        *self
            .dismissed
            .lock()
            .unwrap_or_else(|error| panic!("dismissed: {error}")) = paths.to_vec();
        Ok(())
    }
    fn load_window_frame(&self) -> Option<WindowFrame> {
        None
    }
    fn save_window_frame(&self, _: WindowFrame) -> Result<(), String> {
        Ok(())
    }
    fn load_whats_new_seen(&self) -> Option<String> {
        self.loaded();
        self.whats_new_seen
            .lock()
            .unwrap_or_else(|error| panic!("seen: {error}"))
            .clone()
    }
    fn save_whats_new_seen(&self, version: &str) -> Result<(), String> {
        *self
            .whats_new_seen
            .lock()
            .unwrap_or_else(|error| panic!("seen: {error}")) = Some(version.to_owned());
        Ok(())
    }
    fn reconcile_launch_at_login(&self, _: bool) -> Result<(), String> {
        Ok(())
    }
}

fn install_store(store: &Arc<DismissalStore>, cx: &mut TestAppContext) {
    let preferences: Arc<dyn PreferenceStore> = store.clone();
    let stored = StoredPreferences::load(&*preferences);
    cx.update(|cx| {
        Host {
            preferences,
            ..Host::inert()
        }
        .install(cx);
        install(stored, cx);
    });
}

#[gpui::test]
fn the_whats_new_version_seen_is_remembered_and_saved(cx: &mut TestAppContext) {
    let store = Arc::new(DismissalStore {
        whats_new_seen: Mutex::new(Some("0.1.0".to_owned())),
        ..DismissalStore::default()
    });
    install_store(&store, cx);
    assert_eq!(cx.update(whats_new_seen).as_deref(), Some("0.1.0"));
    cx.update(|cx| set_whats_new_seen("0.2.0", cx));
    assert_eq!(cx.update(whats_new_seen).as_deref(), Some("0.2.0"));
    cx.run_until_parked();
    assert_eq!(store.load_whats_new_seen().as_deref(), Some("0.2.0"));
}

#[gpui::test]
fn installed_preferences_are_read_without_the_store(cx: &mut TestAppContext) {
    let store = Arc::new(DismissalStore::default());
    install_store(&store, cx);
    let loads = store.loads.load(Ordering::SeqCst);
    cx.update(|cx| {
        assert_eq!(current_theme(cx), (ThemePreference::Light, None));
        assert!(!update_automatically(cx));
        assert_eq!(current_agent_writes(cx).0, AgentWritePolicy::default());
        assert_eq!(current_agent_evals(cx).0, AgentEvalSettings::default());
        assert_eq!(load_setup(cx), (SetupPreferences::default(), None));
        assert_eq!(dismissed_project_suggestions(cx), Vec::<PathBuf>::new());
    });
    assert_eq!(store.loads.load(Ordering::SeqCst), loads);
}

/// "Don't suggest" adds the folder to the stored list once, keeping what was dismissed
/// before, and the list reads back at once, before the write lands.
#[gpui::test]
fn dismissing_a_suggestion_persists_the_whole_list(cx: &mut TestAppContext) {
    let earlier = PathBuf::from("/work/old");
    let comfy = PathBuf::from("/work/comfy-app");
    let store = Arc::new(DismissalStore {
        dismissed: Mutex::new(vec![earlier.clone()]),
        ..DismissalStore::default()
    });
    install_store(&store, cx);
    let first = cx.update(|cx| dismiss_project_suggestion(comfy.clone(), cx));
    let again = cx.update(|cx| dismiss_project_suggestion(comfy.clone(), cx));
    assert_eq!(
        cx.update(dismissed_project_suggestions),
        vec![earlier.clone(), comfy.clone()]
    );
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(first), Ok(()));
    assert_eq!(cx.foreground_executor().block_test(again), Ok(()));
    assert_eq!(
        store.load_dismissed_project_suggestions(),
        vec![earlier, comfy]
    );
}
