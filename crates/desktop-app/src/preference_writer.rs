use crate::editors::Editor;
use crate::host::Host;
use crate::preferences::{
    AppearancePreferences, InertPreferences, LibraryLayout, PreferenceStore, ThemePreference,
};
use async_channel::{Receiver, Sender};
use gpui::{App, AppContext as _, Global, Subscription, Task};
use runtime::preferences::eval_setup::EvalSetup;
use runtime::preferences::{AgentEvalSettings, AgentWritePolicy, SetupPreferences, WindowFrame};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PreferenceError {
    #[error("preference could not be loaded: {0}")]
    Load(String),
    #[error("preference could not be queued for saving")]
    NotQueued,
    #[error("preference could not be saved: {0}")]
    Save(String),
    #[error("login setting could not be changed: {0}")]
    LoginChange(String),
    #[error(
        "login setting could not be saved ({save}); restoring the previous login setting failed: {rollback}"
    )]
    LoginRollback { save: String, rollback: String },
}

type WriteResult = Result<(), PreferenceError>;

/// Read once at startup; nothing reads the store for a preference after that.
#[derive(Clone, Debug)]
pub struct StoredPreferences {
    appearance: AppearancePreferences,
    appearance_error: Option<String>,
    agent_writes: AgentWritePolicy,
    agent_evals: AgentEvalSettings,
    eval_setup: Option<EvalSetup>,
    daily_update_checks: bool,
    setup: SetupPreferences,
    setup_error: Option<String>,
    dismissed_suggestions: Vec<PathBuf>,
    window_frame: Option<WindowFrame>,
    whats_new_seen: Option<String>,
}

impl StoredPreferences {
    /// Touches the filesystem, so it never runs on the main thread.
    #[must_use]
    pub fn load(store: &dyn PreferenceStore) -> Self {
        let (appearance, appearance_error) = store.load_appearance();
        let (setup, setup_error) = store.load_setup();
        Self {
            appearance,
            appearance_error,
            agent_writes: store.load_agent_write_policy(),
            agent_evals: store.load_agent_eval_settings(),
            eval_setup: store.load_eval_setup(),
            daily_update_checks: store.load_daily_update_checks(),
            setup,
            setup_error,
            dismissed_suggestions: store.load_dismissed_project_suggestions(),
            window_frame: store.load_window_frame(),
            whats_new_seen: store.load_whats_new_seen(),
        }
    }

    #[must_use]
    pub fn setup(&self) -> (SetupPreferences, Option<&str>) {
        (self.setup, self.setup_error.as_deref())
    }

    fn unset() -> Self {
        Self::load(&InertPreferences)
    }
}

#[derive(Clone)]
enum PreferenceKind {
    Appearance(AppearancePreferences),
    AgentWrites(AgentWritePolicy),
    AgentEvals(AgentEvalSettings),
    EvalSetup(Option<EvalSetup>),
    DailyUpdateChecks(bool),
    Setup(SetupPreferences),
}

impl PreferenceKind {
    const fn key(&self) -> WriteKey {
        match self {
            Self::Appearance(_) => WriteKey::Appearance,
            Self::AgentWrites(_) => WriteKey::AgentWrites,
            Self::AgentEvals(_) => WriteKey::AgentEvals,
            Self::EvalSetup(_) => WriteKey::EvalSetup,
            Self::DailyUpdateChecks(_) => WriteKey::DailyUpdateChecks,
            Self::Setup(_) => WriteKey::Setup,
        }
    }
}

struct Slot<T> {
    value: T,
    generation: u64,
    error: Option<PreferenceError>,
}

impl<T: Clone> Slot<T> {
    const fn loaded(value: T, error: Option<PreferenceError>) -> Self {
        Self {
            value,
            generation: 0,
            error,
        }
    }

    fn record(&mut self, value: T) -> u64 {
        self.value = value;
        self.error = None;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn current(&self) -> (T, Option<PreferenceError>) {
        (self.value.clone(), self.error.clone())
    }
}

/// Only the key is kept, so the value itself is never copied again.
#[derive(Clone, Copy)]
struct WriteRequest {
    kind: WriteKey,
    generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WriteKey {
    Appearance,
    AgentWrites,
    AgentEvals,
    EvalSetup,
    DailyUpdateChecks,
    Setup,
    DismissedSuggestions,
    WindowFrame,
    WhatsNewSeen,
}

struct PendingWrite {
    key: WriteKey,
    persist: Box<dyn FnOnce() -> WriteResult + Send>,
    completions: Vec<Sender<WriteResult>>,
}

type PendingWrites = Arc<Mutex<VecDeque<PendingWrite>>>;

struct WriteQueue {
    pending: PendingWrites,
    wake: Sender<()>,
}

impl WriteQueue {
    /// A write of the same preference that has not started is replaced, and its callers settle
    /// with this one.
    fn push(
        &self,
        key: WriteKey,
        persist: Box<dyn FnOnce() -> WriteResult + Send>,
        completion: Sender<WriteResult>,
    ) {
        {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(waiting) = pending.iter_mut().find(|write| write.key == key) {
                waiting.persist = persist;
                waiting.completions.push(completion);
            } else {
                pending.push_back(PendingWrite {
                    key,
                    persist,
                    completions: vec![completion],
                });
            }
        }
        let _ = self.wake.try_send(());
    }
}

pub struct PreferenceWriter {
    appearance: Slot<AppearancePreferences>,
    agent_writes: Slot<AgentWritePolicy>,
    agent_evals: Slot<AgentEvalSettings>,
    eval_setup: Slot<Option<EvalSetup>>,
    daily_update_checks: Slot<bool>,
    setup: Slot<SetupPreferences>,
    applied_setup: Arc<Mutex<SetupPreferences>>,
    unsaved_setup: Vec<(u64, SetupPreferenceChange)>,
    dismissed_suggestions: Vec<PathBuf>,
    window_frame: Option<WindowFrame>,
    whats_new_seen: Option<String>,
    queue: Option<WriteQueue>,
    task: Option<Task<()>>,
    _quit_subscription: Subscription,
}

impl Global for PreferenceWriter {}

impl PreferenceWriter {
    fn record(&mut self, kind: PreferenceKind) -> u64 {
        match kind {
            PreferenceKind::Appearance(value) => self.appearance.record(value),
            PreferenceKind::AgentWrites(value) => self.agent_writes.record(value),
            PreferenceKind::AgentEvals(value) => self.agent_evals.record(value),
            PreferenceKind::EvalSetup(value) => self.eval_setup.record(value),
            PreferenceKind::DailyUpdateChecks(value) => self.daily_update_checks.record(value),
            PreferenceKind::Setup(value) => self.setup.record(value),
        }
    }

    const fn generation(&self, key: WriteKey) -> u64 {
        match key {
            WriteKey::Appearance => self.appearance.generation,
            WriteKey::AgentWrites => self.agent_writes.generation,
            WriteKey::AgentEvals => self.agent_evals.generation,
            WriteKey::EvalSetup => self.eval_setup.generation,
            WriteKey::DailyUpdateChecks => self.daily_update_checks.generation,
            WriteKey::Setup => self.setup.generation,
            WriteKey::DismissedSuggestions | WriteKey::WindowFrame | WriteKey::WhatsNewSeen => 0,
        }
    }

    const fn error(&self, key: WriteKey) -> Option<&Option<PreferenceError>> {
        match key {
            WriteKey::Appearance => Some(&self.appearance.error),
            WriteKey::AgentWrites => Some(&self.agent_writes.error),
            WriteKey::AgentEvals => Some(&self.agent_evals.error),
            WriteKey::EvalSetup => Some(&self.eval_setup.error),
            WriteKey::DailyUpdateChecks => Some(&self.daily_update_checks.error),
            WriteKey::Setup => Some(&self.setup.error),
            WriteKey::DismissedSuggestions | WriteKey::WindowFrame | WriteKey::WhatsNewSeen => None,
        }
    }

    const fn error_mut(&mut self, key: WriteKey) -> Option<&mut Option<PreferenceError>> {
        match key {
            WriteKey::Appearance => Some(&mut self.appearance.error),
            WriteKey::AgentWrites => Some(&mut self.agent_writes.error),
            WriteKey::AgentEvals => Some(&mut self.agent_evals.error),
            WriteKey::EvalSetup => Some(&mut self.eval_setup.error),
            WriteKey::DailyUpdateChecks => Some(&mut self.daily_update_checks.error),
            WriteKey::Setup => Some(&mut self.setup.error),
            WriteKey::DismissedSuggestions | WriteKey::WindowFrame | WriteKey::WhatsNewSeen => None,
        }
    }
}

async fn persist_preferences(pending: PendingWrites, wake: Receiver<()>) {
    loop {
        let next = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        let Some(write) = next else {
            if wake.recv().await.is_err() {
                return;
            }
            continue;
        };
        let result = (write.persist)();
        if let Err(error) = &result {
            tracing::warn!(%error, "preference persistence failed");
        }
        for completion in write.completions {
            let _ = completion.try_send(result.clone());
        }
    }
}

/// Install it before anything reads a preference; later calls change nothing.
pub fn install(stored: StoredPreferences, cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        return;
    }
    let pending = PendingWrites::default();
    let (wake, woken) = async_channel::bounded(1);
    let worker = Arc::clone(&pending);
    let task = cx.background_spawn(async move {
        persist_preferences(worker, woken).await;
    });
    let quit_subscription = cx.on_app_quit(|cx| {
        let token = crate::shutdown::track(cx);
        let writer = cx.global_mut::<PreferenceWriter>();
        writer.queue.take();
        let task = writer.task.take();
        async move {
            let _token = token;
            if let Some(task) = task {
                task.await;
            }
        }
    });
    let StoredPreferences {
        appearance,
        appearance_error,
        agent_writes,
        agent_evals,
        eval_setup,
        daily_update_checks,
        setup,
        setup_error,
        dismissed_suggestions,
        window_frame,
        whats_new_seen,
    } = stored;
    cx.set_global(PreferenceWriter {
        appearance: Slot::loaded(appearance, appearance_error.map(PreferenceError::Load)),
        agent_writes: Slot::loaded(agent_writes, None),
        agent_evals: Slot::loaded(agent_evals, None),
        eval_setup: Slot::loaded(eval_setup, None),
        daily_update_checks: Slot::loaded(daily_update_checks, None),
        setup: Slot::loaded(setup, setup_error.map(PreferenceError::Load)),
        applied_setup: Arc::new(Mutex::new(setup)),
        unsaved_setup: Vec::new(),
        dismissed_suggestions,
        window_frame,
        whats_new_seen,
        queue: Some(WriteQueue { pending, wake }),
        task: Some(task),
        _quit_subscription: quit_subscription,
    });
}

fn ensure_writer(cx: &mut App) {
    install(StoredPreferences::unset(), cx);
}

fn save(
    cx: &mut App,
    kind: PreferenceKind,
    persist: impl FnOnce() -> WriteResult + Send + 'static,
) -> (WriteRequest, Task<WriteResult>) {
    save_with(cx, kind, persist, |_, _, _, _| {})
}

fn save_with(
    cx: &mut App,
    kind: PreferenceKind,
    persist: impl FnOnce() -> WriteResult + Send + 'static,
    published: impl FnOnce(&mut App, u64, bool, &WriteResult) + 'static,
) -> (WriteRequest, Task<WriteResult>) {
    ensure_writer(cx);
    let key = kind.key();
    let request = WriteRequest {
        kind: key,
        generation: cx.global_mut::<PreferenceWriter>().record(kind),
    };
    let receiver = queue_write(cx, key, persist);
    let (publish, published_receiver) = async_channel::bounded(1);
    cx.spawn(async move |cx| {
        let Ok(result) = receiver.recv().await else {
            return;
        };
        cx.update(|cx| {
            let current = is_current(request, cx);
            // Writing the global notifies its observers, so an unchanged error is left alone.
            let settled = result.clone().err();
            let changed = cx
                .global::<PreferenceWriter>()
                .error(key)
                .is_some_and(|error| *error != settled);
            if current
                && changed
                && let Some(error) = cx.global_mut::<PreferenceWriter>().error_mut(key)
            {
                *error = settled;
            }
            published(cx, request.generation, current, &result);
        });
        let _ = publish.try_send(result);
    })
    .detach();
    let published = cx.spawn(async move |_| {
        published_receiver
            .recv()
            .await
            .unwrap_or(Err(PreferenceError::NotQueued))
    });
    (request, published)
}

fn queue_write(
    cx: &App,
    key: WriteKey,
    persist: impl FnOnce() -> WriteResult + Send + 'static,
) -> Receiver<WriteResult> {
    let (completion, receiver) = async_channel::bounded(1);
    match &cx.global::<PreferenceWriter>().queue {
        Some(queue) => queue.push(key, Box::new(persist), completion),
        None => {
            let _ = completion.try_send(Err(PreferenceError::NotQueued));
        }
    }
    receiver
}

fn is_current(request: WriteRequest, cx: &App) -> bool {
    cx.global::<PreferenceWriter>().generation(request.kind) == request.generation
}

fn current_appearance(cx: &App) -> (AppearancePreferences, Option<PreferenceError>) {
    cx.try_global::<PreferenceWriter>().map_or_else(
        || (StoredPreferences::unset().appearance, None),
        |writer| writer.appearance.current(),
    )
}

pub fn theme(cx: &App) -> Option<(ThemePreference, Option<PreferenceError>)> {
    cx.try_global::<PreferenceWriter>()
        .map(|_| current_theme(cx))
}

/// Whether the daily pass applies an update it finds (Settings › Sources, Update
/// automatically).
///
/// This is the desired value. Off, sources are still checked and an update waits for Update on
/// the skill's source line.
pub fn update_automatically(cx: &App) -> bool {
    current_update_automatically(cx).0
}

pub fn current_update_automatically(cx: &App) -> (bool, Option<PreferenceError>) {
    cx.try_global::<PreferenceWriter>().map_or_else(
        || (StoredPreferences::unset().daily_update_checks, None),
        |writer| writer.daily_update_checks.current(),
    )
}

pub fn set_update_automatically(enabled: bool, cx: &mut App) {
    let store = Host::get(cx).preferences;
    set_update_automatically_with(enabled, cx, move |enabled| {
        store.save_daily_update_checks(enabled)
    });
}

pub fn set_update_automatically_with(
    enabled: bool,
    cx: &mut App,
    persist: impl FnOnce(bool) -> Result<(), String> + Send + 'static,
) {
    drop(
        save(cx, PreferenceKind::DailyUpdateChecks(enabled), move || {
            persist(enabled).map_err(PreferenceError::Save)
        })
        .1,
    );
}

/// The CLI host re-reads the stored file per request, so a saved change applies at once.
pub fn current_agent_writes(cx: &App) -> (AgentWritePolicy, Option<PreferenceError>) {
    cx.try_global::<PreferenceWriter>().map_or_else(
        || (StoredPreferences::unset().agent_writes, None),
        |writer| writer.agent_writes.current(),
    )
}

pub fn current_theme(cx: &App) -> (ThemePreference, Option<PreferenceError>) {
    let (appearance, error) = current_appearance(cx);
    (appearance.theme, error)
}

pub fn set_theme(theme: ThemePreference, cx: &mut App) {
    let store = Host::get(cx).preferences;
    drop(change_appearance(
        |appearance| appearance.theme = theme,
        cx,
        move |appearance| store.save_appearance(appearance),
    ));
}

pub fn library_layout(cx: &App) -> LibraryLayout {
    current_appearance(cx).0.library_layout
}

pub fn set_library_layout(layout: LibraryLayout, cx: &mut App) {
    let store = Host::get(cx).preferences;
    drop(change_appearance(
        |appearance| appearance.library_layout = layout,
        cx,
        move |appearance| store.save_appearance(appearance),
    ));
}

/// The app files open in; `None` is Automatic.
pub fn editor(cx: &App) -> Option<Editor> {
    current_appearance(cx).0.editor
}

pub fn set_editor(editor: Option<Editor>, cx: &mut App) {
    let store = Host::get(cx).preferences;
    drop(change_appearance(
        |appearance| appearance.editor = editor,
        cx,
        move |appearance| store.save_appearance(appearance),
    ));
}

pub fn change_appearance(
    change: impl FnOnce(&mut AppearancePreferences),
    cx: &mut App,
    persist: impl FnOnce(AppearancePreferences) -> Result<(), String> + Send + 'static,
) -> Task<WriteResult> {
    let (mut appearance, _) = current_appearance(cx);
    change(&mut appearance);
    save(cx, PreferenceKind::Appearance(appearance), move || {
        persist(appearance).map_err(PreferenceError::Save)
    })
    .1
}

pub fn set_agent_writes(policy: AgentWritePolicy, cx: &mut App) {
    let store = Host::get(cx).preferences;
    drop(set_agent_writes_with(policy, cx, move |policy| {
        store.save_agent_write_policy(policy)
    }));
}

pub fn set_agent_writes_with(
    policy: AgentWritePolicy,
    cx: &mut App,
    persist: impl FnOnce(AgentWritePolicy) -> Result<(), String> + Send + 'static,
) -> Task<WriteResult> {
    save(cx, PreferenceKind::AgentWrites(policy), move || {
        persist(policy).map_err(PreferenceError::Save)
    })
    .1
}

/// The CLI host re-reads the stored file per request, so a saved change applies at once.
pub fn current_agent_evals(cx: &App) -> (AgentEvalSettings, Option<PreferenceError>) {
    cx.try_global::<PreferenceWriter>().map_or_else(
        || (StoredPreferences::unset().agent_evals, None),
        |writer| writer.agent_evals.current(),
    )
}

pub fn set_agent_evals(settings: AgentEvalSettings, cx: &mut App) {
    let store = Host::get(cx).preferences;
    drop(set_agent_evals_with(settings, cx, move |settings| {
        store.save_agent_eval_settings(settings)
    }));
}

pub fn set_agent_evals_with(
    settings: AgentEvalSettings,
    cx: &mut App,
    persist: impl FnOnce(AgentEvalSettings) -> Result<(), String> + Send + 'static,
) -> Task<WriteResult> {
    save(cx, PreferenceKind::AgentEvals(settings), move || {
        persist(settings).map_err(PreferenceError::Save)
    })
    .1
}

/// `None` until evals are set up. The CLI host re-reads the stored file per request.
pub fn current_eval_setup(cx: &App) -> (Option<EvalSetup>, Option<PreferenceError>) {
    cx.try_global::<PreferenceWriter>().map_or_else(
        || (StoredPreferences::unset().eval_setup, None),
        |writer| writer.eval_setup.current(),
    )
}

/// None until Setup is confirmed.
#[must_use]
pub fn turned_on_harnesses(cx: &App) -> Vec<domain::harness::HarnessId> {
    let Some(writer) = cx.try_global::<PreferenceWriter>() else {
        return Vec::new();
    };
    let (setup, _) = writer.setup.current();
    if setup.harness_configuration_confirmed {
        engine::harness_catalog::harnesses_from_mask(setup.enabled_harnesses_mask)
    } else {
        Vec::new()
    }
}

pub fn evals_set_up(cx: &App) -> bool {
    cx.try_global::<PreferenceWriter>()
        .is_some_and(|writer| writer.eval_setup.value.is_some())
}

pub fn set_eval_setup(setup: EvalSetup, cx: &mut App) -> Task<WriteResult> {
    let store = Host::get(cx).preferences;
    set_eval_setup_with(setup, cx, move |setup| store.save_eval_setup(setup))
}

pub fn set_eval_setup_with(
    setup: EvalSetup,
    cx: &mut App,
    persist: impl FnOnce(&EvalSetup) -> Result<(), String> + Send + 'static,
) -> Task<WriteResult> {
    let saved = setup.clone();
    save(cx, PreferenceKind::EvalSetup(Some(setup)), move || {
        persist(&saved).map_err(PreferenceError::Save)
    })
    .1
}

pub fn dismissed_project_suggestions(cx: &mut App) -> Vec<PathBuf> {
    ensure_writer(cx);
    cx.global::<PreferenceWriter>()
        .dismissed_suggestions
        .clone()
}

pub fn reload_dismissed_project_suggestions(cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        let dismissed = Host::get(cx)
            .preferences
            .load_dismissed_project_suggestions();
        cx.global_mut::<PreferenceWriter>().dismissed_suggestions = dismissed;
    }
}

pub fn reload_agent_access(cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        let store = Host::get(cx).preferences;
        let writer = cx.global_mut::<PreferenceWriter>();
        writer.agent_writes.record(store.load_agent_write_policy());
        writer.agent_evals.record(store.load_agent_eval_settings());
    }
}

pub fn reload_eval_setup(cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        let setup = Host::get(cx).preferences.load_eval_setup();
        cx.global_mut::<PreferenceWriter>().eval_setup.record(setup);
    }
}

/// Dropping the task leaves the write running.
pub fn dismiss_project_suggestion(path: PathBuf, cx: &mut App) -> Task<WriteResult> {
    let mut dismissed = dismissed_project_suggestions(cx);
    if dismissed.contains(&path) {
        return Task::ready(Ok(()));
    }
    dismissed.push(path);
    cx.global_mut::<PreferenceWriter>()
        .dismissed_suggestions
        .clone_from(&dismissed);
    let store = Host::get(cx).preferences;
    let receiver = queue_write(cx, WriteKey::DismissedSuggestions, move || {
        store
            .save_dismissed_project_suggestions(&dismissed)
            .map_err(PreferenceError::Save)
    });
    cx.background_spawn(async move {
        receiver
            .recv()
            .await
            .unwrap_or(Err(PreferenceError::NotQueued))
    })
}

pub fn window_frame(cx: &mut App) -> Option<WindowFrame> {
    ensure_writer(cx);
    cx.global::<PreferenceWriter>().window_frame
}

pub fn save_window_frame(frame: WindowFrame, cx: &mut App) {
    ensure_writer(cx);
    // Read before writing: writing the global notifies its observers.
    if cx.global::<PreferenceWriter>().window_frame == Some(frame) {
        return;
    }
    cx.global_mut::<PreferenceWriter>().window_frame = Some(frame);
    let store = Host::get(cx).preferences;
    drop(queue_write(cx, WriteKey::WindowFrame, move || {
        store
            .save_window_frame(frame)
            .map_err(PreferenceError::Save)
    }));
}

pub fn whats_new_seen(cx: &mut App) -> Option<String> {
    ensure_writer(cx);
    cx.global::<PreferenceWriter>().whats_new_seen.clone()
}

pub fn set_whats_new_seen(version: &str, cx: &mut App) {
    ensure_writer(cx);
    // Read before writing: writing the global notifies its observers.
    if cx.global::<PreferenceWriter>().whats_new_seen.as_deref() == Some(version) {
        return;
    }
    cx.global_mut::<PreferenceWriter>().whats_new_seen = Some(version.to_owned());
    let store = Host::get(cx).preferences;
    let version = version.to_owned();
    drop(queue_write(cx, WriteKey::WhatsNewSeen, move || {
        store
            .save_whats_new_seen(&version)
            .map_err(PreferenceError::Save)
    }));
}

pub fn reload_whats_new_seen(cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        let seen = Host::get(cx).preferences.load_whats_new_seen();
        cx.global_mut::<PreferenceWriter>().whats_new_seen = seen;
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SetupPreferenceChange {
    Seen,
    Skipped,
    Resumed,
    Completed,
    AutomaticSourceChecks(bool),
    AdoptHarnessPlugins(bool),
    /// When `confirmed`, the harnesses in `offered_mask` are added to those offered.
    Harnesses {
        confirmed: bool,
        enabled_mask: u16,
        offered_mask: u16,
    },
    LaunchAtLogin(bool),
    /// Never offered again.
    HarnessesOffered(u16),
    /// Where an unfinished Setup reopens.
    Step(runtime::preferences::SavedSetupStep),
}

impl SetupPreferenceChange {
    const fn apply(self, preferences: &mut SetupPreferences) {
        match self {
            Self::Seen => preferences.mark_seen(),
            Self::Skipped => preferences.mark_skipped(),
            Self::Resumed => preferences.mark_resumed(),
            Self::Completed => preferences.mark_completed(),
            Self::AutomaticSourceChecks(enabled) => {
                preferences.set_automatic_source_checks(enabled);
            }
            Self::AdoptHarnessPlugins(enabled) => preferences.set_adopt_harness_plugins(enabled),
            Self::Harnesses {
                confirmed,
                enabled_mask,
                offered_mask,
            } => {
                preferences.set_harness_configuration(confirmed, enabled_mask);
                if confirmed {
                    preferences.record_offered_harnesses(offered_mask);
                }
            }
            Self::LaunchAtLogin(enabled) => preferences.set_launch_at_login(enabled),
            Self::HarnessesOffered(offered_mask) => {
                preferences.record_offered_harnesses(offered_mask);
            }
            Self::Step(step) => preferences.set_setup_step(step),
        }
    }
}

pub fn load_setup(cx: &mut App) -> (SetupPreferences, Option<PreferenceError>) {
    ensure_writer(cx);
    cx.global::<PreferenceWriter>().setup.current()
}

/// The preference file and the login item's plist are never written on the foreground.
///
/// A failed write that is still the latest restores the desired preferences to what is applied.
/// Dropping the task leaves the write and its side effects running.
pub fn change_setup(change: SetupPreferenceChange, cx: &mut App) -> Task<WriteResult> {
    let store = Host::get(cx).preferences;
    let login = Arc::clone(&store);
    change_setup_with(
        change,
        cx,
        move |preferences| store.save_setup(preferences),
        move |enabled| login.reconcile_launch_at_login(enabled),
    )
}

/// Offers included, which no [`SetupPreferenceChange`] can shrink.
#[cfg(any(test, feature = "test-support"))]
pub fn restore_setup(preferences: SetupPreferences, cx: &mut App) -> Task<WriteResult> {
    let store = Host::get(cx).preferences;
    let login = Arc::clone(&store);
    ensure_writer(cx);
    let applied = Arc::clone(&cx.global::<PreferenceWriter>().applied_setup);
    let (_, saved) = save_with(
        cx,
        PreferenceKind::Setup(preferences),
        move || {
            let mut applied = applied.lock().unwrap_or_else(PoisonError::into_inner);
            let (held, result) = persist_setup(
                *applied,
                preferences,
                move |preferences| store.save_setup(preferences),
                move |enabled| login.reconcile_launch_at_login(enabled),
            );
            *applied = held;
            result
        },
        settle_setup,
    );
    saved
}

fn change_setup_with(
    change: SetupPreferenceChange,
    cx: &mut App,
    save_preferences: impl FnOnce(SetupPreferences) -> Result<(), String> + Send + 'static,
    reconcile_login: impl FnMut(bool) -> Result<(), String> + Send + 'static,
) -> Task<WriteResult> {
    let (mut next, _) = load_setup(cx);
    change.apply(&mut next);
    let applied = Arc::clone(&cx.global::<PreferenceWriter>().applied_setup);
    let (request, saved) = save_with(
        cx,
        PreferenceKind::Setup(next),
        move || {
            let mut applied = applied.lock().unwrap_or_else(PoisonError::into_inner);
            let (held, result) = persist_setup(*applied, next, save_preferences, reconcile_login);
            *applied = held;
            result
        },
        settle_setup,
    );
    cx.global_mut::<PreferenceWriter>()
        .unsaved_setup
        .push((request.generation, change));
    saved
}

fn settle_setup(cx: &mut App, generation: u64, current: bool, result: &WriteResult) {
    let writer = cx.global_mut::<PreferenceWriter>();
    match result {
        Ok(()) => {
            let saved = writer
                .unsaved_setup
                .iter()
                .take_while(|(carried_by, _)| *carried_by <= generation)
                .count();
            let saved = writer
                .unsaved_setup
                .drain(..saved)
                .map(|(_, change)| change)
                .collect::<Vec<_>>();
            for change in saved {
                apply_setup_side_effects(change, cx);
            }
        }
        Err(_) if current => {
            writer.setup.value = *writer
                .applied_setup
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            writer.unsaved_setup.clear();
        }
        Err(_) => {}
    }
}

fn apply_setup_side_effects(change: SetupPreferenceChange, cx: &mut App) {
    let Some(supervisor) = cx.try_global::<crate::supervisor::ApplicationSupervisor>() else {
        return;
    };
    let handle = supervisor.handle();
    match change {
        SetupPreferenceChange::AutomaticSourceChecks(enabled) => {
            handle.set_automatic_source_checks(enabled, cx);
        }
        SetupPreferenceChange::AdoptHarnessPlugins(true) => handle.adopt_harness_plugins(),
        SetupPreferenceChange::Harnesses {
            confirmed,
            enabled_mask,
            ..
        } => {
            handle.configure_harnesses(
                cx,
                confirmed,
                engine::harness_catalog::harnesses_from_mask(enabled_mask),
            );
        }
        _ => {}
    }
}

fn persist_setup(
    applied: SetupPreferences,
    next: SetupPreferences,
    save: impl FnOnce(SetupPreferences) -> Result<(), String>,
    mut reconcile_login: impl FnMut(bool) -> Result<(), String>,
) -> (SetupPreferences, WriteResult) {
    let login_changed = next.launch_at_login != applied.launch_at_login;
    if login_changed && let Err(error) = reconcile_login(next.launch_at_login) {
        return (applied, Err(PreferenceError::LoginChange(error)));
    }
    match save(next) {
        Ok(()) => (next, Ok(())),
        Err(save) => {
            if login_changed && let Err(rollback) = reconcile_login(applied.launch_at_login) {
                // The file keeps `applied`; the login item stays as `next` asked.
                let mut held = applied;
                held.set_launch_at_login(next.launch_at_login);
                return (held, Err(PreferenceError::LoginRollback { save, rollback }));
            }
            (applied, Err(PreferenceError::Save(save)))
        }
    }
}

#[cfg(test)]
#[allow(clippy::needless_pass_by_ref_mut)]
#[path = "preference_writer_tests.rs"]
mod tests;
