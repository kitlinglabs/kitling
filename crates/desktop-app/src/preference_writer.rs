use crate::host::Host;
use crate::preferences::{
    AppearancePreferences, InertPreferences, PreferenceStore, ThemePreference,
};
use async_channel::{Receiver, Sender};
use gpui::{App, AppContext as _, Global, Subscription, Task};
use runtime::preferences::eval_setup::EvalSetup;
use runtime::preferences::{AgentEvalSettings, AgentWritePolicy, SetupPreferences, WindowFrame};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

/// Why a preference could not be loaded or persisted. Presentation decides the copy.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PreferenceError {
    /// The stored preference could not be read; the default is in effect.
    #[error("preference could not be loaded: {0}")]
    Load(String),
    /// The writer has stopped for quit and admits no write.
    #[error("preference could not be queued for saving")]
    NotQueued,
    /// The preference store rejected the write.
    #[error("preference could not be saved: {0}")]
    Save(String),
    /// The login item could not be changed, so nothing was saved.
    #[error("login setting could not be changed: {0}")]
    LoginChange(String),
    /// Saving failed after the login item changed, and restoring it failed too.
    #[error(
        "login setting could not be saved ({save}); restoring the previous login setting failed: {rollback}"
    )]
    LoginRollback { save: String, rollback: String },
}

type WriteResult = Result<(), PreferenceError>;

/// Every stored preference, read once at startup.
///
/// [`Self::load`] reads the store, so the composition root runs it off the main thread and
/// [`install`]s the writer from the result; nothing reads the store for a preference after that.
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
    /// Reads every preference from `store`. It touches the filesystem, so it never runs on the
    /// main thread.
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

    /// The stored setup preferences, and why they could not be read (the defaults are in effect
    /// then).
    #[must_use]
    pub fn setup(&self) -> (SetupPreferences, Option<&str>) {
        (self.setup, self.setup_error.as_deref())
    }

    /// What a process that installed no store reads: every default.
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

/// One preference's desired value, write generation, and last failure.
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

    /// Records a newly desired value and returns the generation of its write.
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

/// Which preference a write carries and its generation; only the key is kept, so the value
/// itself is never copied again.
#[derive(Clone, Copy)]
struct WriteRequest {
    kind: WriteKey,
    generation: u64,
}

/// Which preference a write persists. Each write carries the whole of its preference, so a
/// newer one replaces a write of the same preference that has not started.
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

/// A write waiting for the worker, and every caller waiting on it: the writes it replaced settle
/// with its result, since it persists their values too.
struct PendingWrite {
    key: WriteKey,
    persist: Box<dyn FnOnce() -> WriteResult + Send>,
    completions: Vec<Sender<WriteResult>>,
}

/// The writes waiting for the worker: at most one per preference, its latest, in the order each
/// preference was first queued.
type PendingWrites = Arc<Mutex<VecDeque<PendingWrite>>>;

/// The foreground's end of the background writer.
struct WriteQueue {
    pending: PendingWrites,
    /// Wakes the worker, which drains every pending write per wake, so one queued wake is enough.
    wake: Sender<()>,
}

impl WriteQueue {
    /// Queues `persist` for `key`. A write of the same preference that has not started is
    /// replaced and never runs, and its callers settle with this one: the newest value always
    /// waits, however many writes came before it.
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
    /// The setup preferences the preference file and the login item hold, as the last setup
    /// write left them. Each setup write starts from them, so a write that replaced older ones
    /// changes the login item only where it differs from what is applied.
    applied_setup: Arc<Mutex<SetupPreferences>>,
    /// Setup changes not yet persisted, each with the generation of the write that first
    /// carried it. Every later setup write carries them too, so the first to succeed applies
    /// their supervisor side effects.
    unsaved_setup: Vec<(u64, SetupPreferenceChange)>,
    /// The folders not to suggest as Projects; see [`dismissed_project_suggestions`].
    dismissed_suggestions: Vec<PathBuf>,
    /// The main window's frame as last saved, or as read at startup.
    window_frame: Option<WindowFrame>,
    /// The version whose What's new was last seen, as read at startup or recorded since.
    whats_new_seen: Option<String>,
    /// `None` once quit stopped admitting writes.
    queue: Option<WriteQueue>,
    task: Option<Task<()>>,
    drained: Receiver<()>,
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

/// The background writer: runs each pending write in turn and settles its callers, until quit
/// closes the wake and nothing is left.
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

pub(crate) fn shutdown_completion(cx: &App) -> Option<Receiver<()>> {
    cx.try_global::<PreferenceWriter>()
        .map(|writer| writer.drained.clone())
}

/// Installs the preference writer over `stored`, the preferences read at startup, and starts
/// its background writer. Install it before anything reads a preference; later calls change
/// nothing.
pub fn install(stored: StoredPreferences, cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        return;
    }
    let pending = PendingWrites::default();
    let (wake, woken) = async_channel::bounded(1);
    let (drained_sender, drained) = async_channel::bounded::<()>(1);
    let worker = Arc::clone(&pending);
    let task = cx.background_spawn(async move {
        persist_preferences(worker, woken).await;
        drop(drained_sender);
    });
    let quit_subscription = cx.on_app_quit(|cx| {
        let writer = cx.global_mut::<PreferenceWriter>();
        writer.queue.take();
        let task = writer.task.take();
        async move {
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
        drained,
        _quit_subscription: quit_subscription,
    });
}

/// Installs the writer over the defaults when the process installed none (tests): no store is
/// read here.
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

/// Records `kind` as the desired value at once and persists it through the background writer,
/// replacing a write of the same preference that has not started. Once the write settles, the
/// slot's failure is recorded (when this write is still the latest for its preference) and
/// `published` runs on the foreground, given this write's generation and whether it is still
/// current; the returned task resolves to the result after both. The write and its publication
/// run whether or not the caller awaits or drops that task.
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

/// Queues `persist` for `key` on the installed writer; the receiver gets its result, or
/// [`PreferenceError::NotQueued`] once quit stopped the writer.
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

/// The desired appearance and its last failure; the default before the writer is installed.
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
    cx.try_global::<PreferenceWriter>().map_or_else(
        || StoredPreferences::unset().daily_update_checks,
        |writer| writer.daily_update_checks.current().0,
    )
}

/// Turns Update automatically on or off and persists it.
pub fn set_update_automatically(enabled: bool, cx: &mut App) {
    let store = Host::get(cx).preferences;
    drop(
        save(cx, PreferenceKind::DailyUpdateChecks(enabled), move || {
            store
                .save_daily_update_checks(enabled)
                .map_err(PreferenceError::Save)
        })
        .1,
    );
}

/// The desired agent write policy and its last failure.
///
/// The CLI host re-reads the stored file per request, so a saved change applies
/// to the next agent request.
pub fn current_agent_writes(cx: &App) -> (AgentWritePolicy, Option<PreferenceError>) {
    cx.try_global::<PreferenceWriter>().map_or_else(
        || (StoredPreferences::unset().agent_writes, None),
        |writer| writer.agent_writes.current(),
    )
}

/// The desired theme and the last failure to load or save it.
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

/// Applies `change` to the desired appearance and persists all of it: the fields share one
/// file, so the latest write holds the latest of each.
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

/// The desired agent eval settings and their last failure.
///
/// The CLI host re-reads the stored file per request, so a saved change applies
/// to the next agent request.
pub fn current_agent_evals(cx: &App) -> (AgentEvalSettings, Option<PreferenceError>) {
    cx.try_global::<PreferenceWriter>().map_or_else(
        || (StoredPreferences::unset().agent_evals, None),
        |writer| writer.agent_evals.current(),
    )
}

/// Saves "Agents can run evals", "Agents can read eval transcripts" and the budget together.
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

/// Set up evals as desired, and its last failure to save; `None` until evals are set up.
///
/// The CLI host re-reads the stored file per request, so a saved setup applies to the next
/// agent request.
pub fn current_eval_setup(cx: &App) -> (Option<EvalSetup>, Option<PreferenceError>) {
    cx.try_global::<PreferenceWriter>().map_or_else(
        || (StoredPreferences::unset().eval_setup, None),
        |writer| writer.eval_setup.current(),
    )
}

/// Whether evals are set up, without copying the setup.
pub fn evals_set_up(cx: &App) -> bool {
    cx.try_global::<PreferenceWriter>()
        .is_some_and(|writer| writer.eval_setup.value.is_some())
}

/// Saves Set up evals. It applies at once; the task resolves once it is stored.
pub fn set_eval_setup(setup: EvalSetup, cx: &mut App) -> Task<WriteResult> {
    let store = Host::get(cx).preferences;
    set_eval_setup_with(setup, cx, move |setup| store.save_eval_setup(setup))
}

/// [`set_eval_setup`] with its own store write, for tests.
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

/// The folders the user asked not to be suggested as Projects again.
pub fn dismissed_project_suggestions(cx: &mut App) -> Vec<PathBuf> {
    ensure_writer(cx);
    cx.global::<PreferenceWriter>()
        .dismissed_suggestions
        .clone()
}

/// Reads the dismissed folders from the store again, for a verify frame that starts from a
/// cleared store while the process keeps running.
pub fn reload_dismissed_project_suggestions(cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        let dismissed = Host::get(cx)
            .preferences
            .load_dismissed_project_suggestions();
        cx.global_mut::<PreferenceWriter>().dismissed_suggestions = dismissed;
    }
}

/// Reads the agent access settings from the store again, for a verify frame that starts from a
/// cleared store while the process keeps running.
pub fn reload_agent_access(cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        let store = Host::get(cx).preferences;
        let writer = cx.global_mut::<PreferenceWriter>();
        writer.agent_writes.record(store.load_agent_write_policy());
        writer.agent_evals.record(store.load_agent_eval_settings());
    }
}

/// Reads Set up evals from the store again, for a verify frame that starts from a cleared (or
/// seeded) store while the process keeps running.
pub fn reload_eval_setup(cx: &mut App) {
    if cx.has_global::<PreferenceWriter>() {
        let setup = Host::get(cx).preferences.load_eval_setup();
        cx.global_mut::<PreferenceWriter>().eval_setup.record(setup);
    }
}

/// Stops suggesting `path` as a Project ("Don't suggest").
///
/// It leaves the suggestions at once and the whole list is persisted through the background
/// writer, so the latest dismissal is the one stored. The task resolves to the write's
/// result; dropping it leaves the write running.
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

/// The main window's last saved frame, as read at startup or saved since.
pub fn window_frame(cx: &mut App) -> Option<WindowFrame> {
    ensure_writer(cx);
    cx.global::<PreferenceWriter>().window_frame
}

/// Remembers the main window's frame and persists it through the background writer; a newer
/// frame replaces one not yet written. An unchanged frame is not written again.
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

/// The version whose What's new was last seen, as read at startup or recorded since; `None`
/// when none was ever recorded (a first install).
pub fn whats_new_seen(cx: &mut App) -> Option<String> {
    ensure_writer(cx);
    cx.global::<PreferenceWriter>().whats_new_seen.clone()
}

/// Records `version` as the one whose What's new was seen and persists it through the
/// background writer. An unchanged version is not written again.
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

/// Reads the What's new version seen from the store again, for a verify frame that starts from
/// a cleared (or seeded) store while the process keeps running.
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
    /// Bring the plugins the harnesses installed into the Library on their own.
    AdoptHarnessPlugins(bool),
    Harnesses {
        confirmed: bool,
        enabled_mask: u16,
    },
    LaunchAtLogin(bool),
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
            } => preferences.set_harness_configuration(confirmed, enabled_mask),
            Self::LaunchAtLogin(enabled) => preferences.set_launch_at_login(enabled),
        }
    }
}

/// The desired setup preferences and their last failure.
pub fn load_setup(cx: &mut App) -> (SetupPreferences, Option<PreferenceError>) {
    ensure_writer(cx);
    cx.global::<PreferenceWriter>().setup.current()
}

/// Applies `change` to the desired setup preferences at once and persists them.
///
/// Any login-item change is persisted with them through the background writer: the
/// preference file and the login item's plist are never written on the foreground.
///
/// The returned task resolves to the write's result once it settles; dropping it leaves the
/// write and its side effects running. By then a failed write that
/// is still the latest has restored the desired preferences to what is applied, and a
/// successful one has applied its supervisor side effects (source checking and Harness
/// configuration).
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

/// Settles setup write `generation` on the foreground. A success persisted every change
/// recorded up to it, so the supervisor follows each in order. A failure that is still the
/// latest returns the desired preferences to what is applied, dropping the unsaved changes; an
/// older failure leaves them to the newer write that carries them.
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

/// Applies a persisted setup change to the supervisor. Completions arrive in write order, so the
/// supervisor ends on the latest saved value.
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

/// Persists the setup preferences `next` over `applied`, what the preference file and the login
/// item hold now, and returns what they hold afterwards with the write's result.
///
/// The login item changes only where `next` differs from `applied`, so a write that replaced
/// older ones still leaves the login item as `next` asks; it is restored when saving fails.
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
#[allow(clippy::needless_pass_by_ref_mut)] // `#[gpui::test]` passes `&mut TestAppContext`.
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn dark() -> PreferenceKind {
        PreferenceKind::Appearance(AppearancePreferences {
            theme: ThemePreference::Dark,
        })
    }

    /// Records what `save` receives, then answers `answer`.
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
        let (held, result) =
            persist_setup(applied, next, |_| Ok(()), |_| panic!("login is unrelated"));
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
    fn shutdown_completion_waits_for_pending_preference_failures(cx: &mut TestAppContext) {
        let (drained, result) = cx.update(|cx| {
            let (_, result) = save(cx, dark(), || {
                Err(PreferenceError::Save(
                    "final preference write failed".to_owned(),
                ))
            });
            let drained =
                shutdown_completion(cx).unwrap_or_else(|| panic!("missing preference drain"));
            assert!(!drained.is_closed());
            cx.global_mut::<PreferenceWriter>().queue.take();
            (drained, result)
        });
        cx.run_until_parked();
        assert_eq!(
            cx.foreground_executor().block_test(result),
            Err(PreferenceError::Save(
                "final preference write failed".to_owned()
            ))
        );
        assert!(drained.is_closed());
    }

    /// More writes of one preference than the old bounded queue held: the newest is admitted,
    /// only it is written, and every caller settles with its result.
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
        let model = |name: &str| {
            EvalModel::new(name).unwrap_or_else(|error| panic!("model {name}: {error}"))
        };
        EvalSetup::new(
            std::collections::BTreeMap::from([(
                domain::harness::HarnessId::ClaudeCode,
                model("sonnet"),
            )]),
            model("haiku"),
        )
        .unwrap_or_else(|error| panic!("setup: {error}"))
    }

    /// Saving Set up evals applies at once, before the write lands, and stores it once.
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

    /// A failed write keeps the setup the person chose and says why it wasn't stored.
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

    /// Two changes queued together persist in one write, which applies both to the supervisor.
    #[gpui::test]
    fn setup_changes_queued_together_persist_once_and_reach_the_supervisor(
        cx: &mut TestAppContext,
    ) {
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

    /// The write that replaced older login changes changes the login item against what is
    /// applied, not against the replaced write's value.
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

    /// Write A fails after write B was queued. B was built on A's desired value, so it persists
    /// A's change; the supervisor must follow it too.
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

    /// The version whose What's new was seen reads back at once and reaches the store.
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

    /// The installed preferences answer every read: the store is read once, at startup.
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
}
