use crate::presenters::preference_error_message;
use crate::shell::navigation::SettingsPage;
use desktop_app::account::AccountSessionState;
use desktop_app::account_session::{AccountAuthError, AccountRuntime};
use desktop_app::navigation::Route;
use desktop_app::preference_writer::{self, PreferenceError, SetupPreferenceChange};
use desktop_app::preferences::ThemePreference;
use desktop_app::updater;
use gpui::{
    App, AppContext as _, Context, Entity, SharedString, Subscription, Task, Window,
    WindowAppearance,
};
use gpui_component::{Theme, ThemeMode};
use gpui_updater::{UpdateStatus, Updater};
use runtime::preferences::{AgentEvalSettings, AgentWritePolicy, SetupPreferences};

#[derive(PartialEq)]
pub(crate) struct SettingsPreferences {
    pub(crate) theme: ThemePreference,
    pub(crate) theme_error: Option<SharedString>,
    pub(crate) setup: SetupPreferences,
    pub(crate) setup_error: Option<SharedString>,
    pub(crate) agent_writes: AgentWritePolicy,
    pub(crate) agent_writes_error: Option<SharedString>,
    /// "Agents can run evals", "Agents can read eval transcripts" and the budget.
    pub(crate) agent_evals: AgentEvalSettings,
    pub(crate) agent_evals_error: Option<SharedString>,
}

/// A navigation that the instruction editor's discard prompt holds. It is never stored: it
/// travels with the prompt, so Discard resumes it and everything else (Keep editing, a refused
/// or failed discard, a switch, a save that closes the editor first) drops it with the prompt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HeldNavigation {
    /// Open another harness instruction page.
    Instruction(HarnessInstruction),
    /// Show another Settings page.
    Page(SettingsPage),
    /// Leave Settings for the route it was opened from.
    Leave,
    /// Show another route with its plain command.
    Route(Route),
    /// New prompt: a new draft on Prompts.
    NewPrompt,
    /// New context: Contexts, asking for the new collection's name.
    NewContext,
    /// A kind filter chosen on Resources.
    Filter(crate::routes::library::library_projection::KindFilter),
    /// A confirmed global search result.
    SearchResult(crate::routes::search::global_search_route::GlobalSearchTarget),
    /// An imported Resource to show on Resources.
    Imported(domain::identifiers::ResourceId),
    /// Skip Setup.
    SkipSetup,
    /// Return to the Library from Setup.
    ReturnToLibrary,
    /// Check for Updates: About, then the check.
    UpdateCheck,
    /// Step back in the navigation history.
    Back,
    /// Step forward in the navigation history.
    Forward,
}

/// A harness instruction: the Resource that holds it (`None` before it is created) and the
/// harness it is for.
pub(crate) type HarnessInstruction = (
    Option<domain::identifiers::ResourceId>,
    domain::harness::HarnessId,
);

impl SettingsPreferences {
    fn read(cx: &mut App) -> Self {
        let (setup, setup_error) = preference_writer::load_setup(cx);
        let (theme, theme_error) = preference_writer::current_theme(cx);
        let (agent_writes, agent_writes_error) = preference_writer::current_agent_writes(cx);
        let (agent_evals, agent_evals_error) = preference_writer::current_agent_evals(cx);
        let copy = |error: PreferenceError| preference_error_message(&error).into();
        Self {
            theme,
            theme_error: theme_error.map(copy),
            setup,
            setup_error: setup_error.map(copy),
            agent_writes,
            agent_writes_error: agent_writes_error.map(copy),
            agent_evals,
            agent_evals_error: agent_evals_error.map(copy),
        }
    }
}

/// Window-owned Settings navigation with a shared process account session.
pub struct SettingsRoute {
    /// The instruction page waiting for its Resource's detail before its editor opens.
    pending_instruction: Option<HarnessInstruction>,
    /// The instruction page shown in place of the Harnesses list.
    instruction_target: Option<HarnessInstruction>,
    preferences: SettingsPreferences,
    _preference_subscription: Subscription,
    page: SettingsPage,
    return_route: Route,
    account_runtime: Entity<AccountRuntime>,
    updater: Entity<Updater>,
    _updater_subscription: Subscription,
}

impl SettingsRoute {
    pub(crate) fn new(account_runtime: Entity<AccountRuntime>, cx: &mut Context<Self>) -> Self {
        let preferences = SettingsPreferences::read(cx);
        let releases = desktop_app::host::Host::get(cx).releases;
        let updater = cx.new(|cx| {
            let version = match gpui_updater::Version::parse(env!("CARGO_PKG_VERSION")) {
                Ok(version) => version,
                Err(error) => panic!("invalid package version: {error}"),
            };
            updater::new(version, &releases, cx)
        });
        let updater_subscription = cx.observe(&updater, |_, _, cx| {
            cx.notify();
        });
        let subscription = cx.observe_global::<preference_writer::PreferenceWriter>(|this, cx| {
            this.refresh_preferences(cx);
        });
        Self {
            preferences,
            pending_instruction: None,
            instruction_target: None,
            _preference_subscription: subscription,
            page: SettingsPage::General,
            return_route: Route::Resources,
            account_runtime,
            updater,
            _updater_subscription: updater_subscription,
        }
    }

    /// Re-reads the preferences; the writer notifies for every preference it holds (the window
    /// frame among them), so only a change Settings shows notifies its views.
    fn refresh_preferences(&mut self, cx: &mut Context<Self>) {
        let preferences = SettingsPreferences::read(cx);
        if preferences != self.preferences {
            self.preferences = preferences;
            cx.notify();
        }
    }

    pub(crate) const fn preferences(&self) -> &SettingsPreferences {
        &self.preferences
    }

    /// Applies `change` at once; the setup write runs in the background and the task resolves to
    /// its result.
    pub(crate) fn change_setup(
        &mut self,
        change: SetupPreferenceChange,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), PreferenceError>> {
        let saved = preference_writer::change_setup(change, cx);
        self.refresh_preferences(cx);
        saved
    }

    pub(crate) fn set_theme(
        &mut self,
        preference: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preferences.theme == preference && self.preferences.theme_error.is_none() {
            return;
        }
        preference_writer::set_theme(preference, cx);
        self.refresh_preferences(cx);
        Self::apply_theme(preference, window, cx);
    }

    pub(crate) fn set_agent_writes(&mut self, policy: AgentWritePolicy, cx: &mut Context<Self>) {
        if self.preferences.agent_writes == policy && self.preferences.agent_writes_error.is_none()
        {
            return;
        }
        preference_writer::set_agent_writes(policy, cx);
        self.refresh_preferences(cx);
    }

    /// Saves the eval switches and budget together; nothing is written when they are unchanged
    /// and the last save succeeded.
    pub(crate) fn set_agent_evals(&mut self, settings: AgentEvalSettings, cx: &mut Context<Self>) {
        if self.preferences.agent_evals == settings && self.preferences.agent_evals_error.is_none()
        {
            return;
        }
        preference_writer::set_agent_evals(settings, cx);
        self.refresh_preferences(cx);
    }

    pub(crate) fn apply_theme(preference: ThemePreference, window: &mut Window, cx: &mut App) {
        match preference {
            ThemePreference::System => {
                cx.set_window_appearance(None);
                Theme::sync_system_appearance(Some(window), cx);
            }
            ThemePreference::Light => {
                cx.set_window_appearance(Some(WindowAppearance::Light));
                Theme::change(ThemeMode::Light, Some(window), cx);
            }
            ThemePreference::Dark => {
                cx.set_window_appearance(Some(WindowAppearance::Dark));
                Theme::change(ThemeMode::Dark, Some(window), cx);
            }
        }
    }

    pub(crate) const fn page(&self) -> SettingsPage {
        self.page
    }

    pub(crate) const fn return_route(&self) -> Route {
        self.return_route
    }

    pub(crate) const fn pending_instruction(&self) -> Option<&HarnessInstruction> {
        self.pending_instruction.as_ref()
    }

    pub(crate) const fn instruction_target(&self) -> Option<&HarnessInstruction> {
        self.instruction_target.as_ref()
    }

    /// Replaces the instruction state with `change`, notifying observers when it changed.
    fn update_instruction(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Option<HarnessInstruction>, &mut Option<HarnessInstruction>),
    ) {
        let (pending_before, target_before) = (
            self.pending_instruction.clone(),
            self.instruction_target.clone(),
        );
        change(&mut self.pending_instruction, &mut self.instruction_target);
        if self.pending_instruction != pending_before || self.instruction_target != target_before {
            cx.notify();
        }
    }

    pub(crate) fn set_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        if page != SettingsPage::Harnesses {
            self.close_instruction(cx);
        }
        if self.page != page {
            self.page = page;
            cx.notify();
        }
    }

    /// Opens the instruction page for `instruction`, waiting for its Resource's detail.
    pub(crate) fn open_instruction(
        &mut self,
        instruction: HarnessInstruction,
        cx: &mut Context<Self>,
    ) {
        self.update_instruction(cx, |pending, target| {
            *pending = Some(instruction.clone());
            *target = Some(instruction);
        });
    }

    /// Waits again for the detail of the instruction page's Resource.
    pub(crate) fn await_instruction_detail(
        &mut self,
        instruction: HarnessInstruction,
        cx: &mut Context<Self>,
    ) {
        self.update_instruction(cx, |pending, _| *pending = Some(instruction));
    }

    /// The instruction page's detail loaded and its editor opened.
    pub(crate) fn instruction_editor_opened(
        &mut self,
        instruction: HarnessInstruction,
        cx: &mut Context<Self>,
    ) {
        self.update_instruction(cx, |pending, target| {
            *pending = None;
            *target = Some(instruction);
        });
    }

    /// Shows the instruction page for a harness that has no instructions yet.
    pub(crate) fn start_new_instruction(
        &mut self,
        harness: domain::harness::HarnessId,
        cx: &mut Context<Self>,
    ) {
        self.update_instruction(cx, |_, target| {
            *target = Some((None, harness));
        });
    }

    /// Stops waiting for an instruction page's detail.
    pub(crate) fn drop_pending_instruction(&mut self, cx: &mut Context<Self>) {
        self.update_instruction(cx, |pending, _| *pending = None);
    }

    /// Stops waiting for `resource_id`'s detail, which could not be loaded.
    pub(crate) fn instruction_detail_failed(
        &mut self,
        resource_id: &domain::identifiers::ResourceId,
        cx: &mut Context<Self>,
    ) {
        self.update_instruction(cx, |pending, _| {
            if pending
                .as_ref()
                .is_some_and(|(id, _)| id.as_ref() == Some(resource_id))
            {
                *pending = None;
            }
        });
    }

    /// The instruction editor closed; an instruction page returns to the Harnesses list.
    pub(crate) fn instruction_editor_closed(&mut self, cx: &mut Context<Self>) {
        self.update_instruction(cx, |pending, target| {
            if target.is_some() {
                *target = None;
                *pending = None;
            }
        });
    }

    /// Leaves the harness instruction page for the Harnesses list.
    pub(crate) fn close_instruction(&mut self, cx: &mut Context<Self>) {
        self.update_instruction(cx, |pending, target| {
            *target = None;
            *pending = None;
        });
    }

    pub(crate) fn set_return_route(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.return_route != route {
            self.return_route = route;
            cx.notify();
        }
    }

    /// The shell left Settings for `route`: Back from Settings returns there, and no instruction
    /// page stays open.
    pub(crate) fn left_settings(&mut self, route: Route, cx: &mut Context<Self>) {
        self.set_return_route(route, cx);
        self.close_instruction(cx);
    }

    pub(crate) fn account_runtime(&self) -> Entity<AccountRuntime> {
        self.account_runtime.clone()
    }

    pub(crate) fn account_state(&self, cx: &App) -> AccountSessionState {
        self.account_runtime.read(cx).state()
    }

    pub(crate) fn auth_error(&self, cx: &App) -> Option<AccountAuthError> {
        self.account_runtime.read(cx).auth_error().cloned()
    }

    pub(crate) fn updater(&self) -> Entity<Updater> {
        self.updater.clone()
    }

    pub(crate) fn update_status(&self, cx: &App) -> UpdateStatus {
        self.updater.read(cx).status().clone()
    }

    pub(crate) fn update_notes(&self, cx: &App) -> Option<SharedString> {
        self.updater
            .read(cx)
            .available()
            .and_then(|release| release.notes.clone())
            .map(Into::into)
    }

    pub(crate) fn clear_auth_error(&self, cx: &mut App) {
        self.account_runtime
            .update(cx, AccountRuntime::clear_auth_error);
    }
}

#[cfg(test)]
#[allow(clippy::needless_pass_by_ref_mut)] // `#[gpui::test]` passes `&mut TestAppContext`.
#[path = "settings_route_tests.rs"]
mod tests;
