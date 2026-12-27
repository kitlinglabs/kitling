//! Setup's GPUI-owned progress, and the performance milestones of reaching the ready screen.

use desktop_app::diagnostics::{self, Milestone};
use desktop_app::setup::{SetupSession, SetupState};
use domain::harness::HarnessId;
use gpui::{AnyWindowHandle, App, Context, FocusHandle, Focusable, Window};
use runtime::preferences::{SavedSetupStep, SetupPreferences};

#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub(crate) enum SetupStep {
    Tools,
    Review,
    Sources,
    Agents,
    Ready,
}

impl SetupStep {
    const fn saved(self) -> SavedSetupStep {
        match self {
            // Nothing is saved before Review is confirmed, so what it shows is worked out again.
            Self::Tools | Self::Review => SavedSetupStep::Tools,
            Self::Sources => SavedSetupStep::Sources,
            Self::Agents => SavedSetupStep::Agents,
            Self::Ready => SavedSetupStep::Ready,
        }
    }

    /// Where an unfinished Setup reopens: the saved step once the harness choice is confirmed
    /// (the steps after Tools follow it), otherwise Tools.
    pub(crate) const fn resumed(preferences: SetupPreferences) -> Self {
        if !preferences.harness_configuration_confirmed {
            return Self::Tools;
        }
        match preferences.setup_step() {
            SavedSetupStep::Tools => Self::Tools,
            SavedSetupStep::Sources => Self::Sources,
            SavedSetupStep::Agents => Self::Agents,
            SavedSetupStep::Ready => Self::Ready,
        }
    }
}

/// Which of Setup's steps this run shows: a step that does not apply is not asked.
///
/// Review is shown only when a harness is chosen, Sources only when at least one AI harness is
/// detected, and Agents only when a harness is chosen and the bundled command-line tool is
/// available.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StepPlan {
    pub(crate) review: bool,
    pub(crate) sources: bool,
    pub(crate) agents: bool,
}

impl StepPlan {
    pub(crate) fn steps(self) -> Vec<SetupStep> {
        [
            Some(SetupStep::Tools),
            self.review.then_some(SetupStep::Review),
            self.sources.then_some(SetupStep::Sources),
            self.agents.then_some(SetupStep::Agents),
            Some(SetupStep::Ready),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    pub(crate) fn count(self) -> usize {
        self.steps().len()
    }

    pub(crate) fn number(self, step: SetupStep) -> usize {
        let steps = self.steps();
        steps.iter().position(|shown| *shown == step).map_or_else(
            || steps.iter().filter(|shown| **shown < step).count(),
            |index| index + 1,
        )
    }

    pub(crate) fn next(self, step: SetupStep) -> SetupStep {
        self.steps()
            .into_iter()
            .find(|shown| *shown > step)
            .unwrap_or(SetupStep::Ready)
    }

    pub(crate) fn previous(self, step: SetupStep) -> Option<SetupStep> {
        self.steps().into_iter().rev().find(|shown| *shown < step)
    }

    /// `step`, or the next step that applies when this Mac no longer asks it (Setup reopened on
    /// Sources with no harness found, say).
    pub(crate) fn applicable(self, step: SetupStep) -> SetupStep {
        if self.steps().contains(&step) {
            step
        } else {
            self.next(step)
        }
    }

    /// The step whose button saves the choices, so delivery starts: Review, once it has shown
    /// what will change.
    pub(crate) const fn saving_step(self) -> SetupStep {
        if self.review {
            SetupStep::Review
        } else {
            SetupStep::Tools
        }
    }
}

/// GPUI-owned setup progress. Discovery and adoption remain in `SetupSession`.
pub struct SetupRoute {
    session: SetupSession,
    focus_handle: FocusHandle,
    window: AnyWindowHandle,
    step: SetupStep,
    chosen_harnesses: Option<Vec<HarnessId>>,
    /// Setup was opened again (Settings → Run setup again), so it can be left for where it was
    /// opened from.
    rerun: bool,
    /// Setup was done when it was opened again, or had its harnesses confirmed: leaving it
    /// without Done leaves it done.
    reopened_when_complete: bool,
    settings_return: Option<crate::shell::navigation::NavigationLocation>,
}

impl Focusable for SetupRoute {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SetupRoute {
    /// A done or skipped Setup shows its last step; an unfinished one reopens where it was left
    /// ([`SetupStep::resumed`]). Once the choice is confirmed, adding the person's own files does
    /// not wait for it again.
    pub(crate) fn new(preferences: SetupPreferences, window: &Window, cx: &Context<Self>) -> Self {
        let completed = preferences.is_completed();
        let skipped = preferences.is_skipped();
        let confirmed = preferences.harness_configuration_confirmed;
        let (session, step) = if completed || skipped {
            (SetupSession::restored(completed, skipped), SetupStep::Ready)
        } else if confirmed {
            (
                SetupSession::restored(false, false),
                SetupStep::resumed(preferences),
            )
        } else {
            (SetupSession::first_run(), SetupStep::Tools)
        };
        // Back at Tools with harnesses already on, as when Setup is run again: it can be
        // cancelled, which leaves them on, but no longer put off.
        let rerun = confirmed && step == SetupStep::Tools;
        Self {
            session,
            focus_handle: cx.focus_handle(),
            window: window.window_handle(),
            step,
            chosen_harnesses: None,
            rerun,
            reopened_when_complete: rerun,
            settings_return: None,
        }
    }

    pub(crate) const fn step(&self) -> SetupStep {
        self.step
    }

    /// Moves to `step` and saves it, so quitting here reopens Setup here.
    pub(crate) fn set_step(&mut self, step: SetupStep, cx: &mut Context<Self>) {
        if self.step != step {
            self.step = step;
            drop(desktop_app::preference_writer::change_setup(
                desktop_app::preference_writer::SetupPreferenceChange::Step(step.saved()),
                cx,
            ));
            cx.notify();
        }
    }

    /// Opened again: back to Tools. `was_complete` says Setup was done, so leaving it without
    /// Done leaves it done.
    pub(crate) fn restart_steps(&mut self, was_complete: bool, cx: &mut Context<Self>) {
        self.chosen_harnesses = None;
        self.rerun = true;
        self.reopened_when_complete = was_complete;
        self.set_step(SetupStep::Tools, cx);
        cx.notify();
    }

    pub(crate) const fn reopened_when_complete(&self) -> bool {
        self.reopened_when_complete
    }

    /// Records where Settings returned to, when Setup is opened from Settings (`None` otherwise).
    pub(crate) fn set_settings_return(
        &mut self,
        location: Option<crate::shell::navigation::NavigationLocation>,
    ) {
        self.settings_return = location;
    }

    pub(crate) fn settings_return(&self) -> Option<crate::shell::navigation::NavigationLocation> {
        self.settings_return.clone()
    }

    pub(crate) const fn is_rerun(&self) -> bool {
        self.rerun
    }

    /// Undoing Setup turned every harness off.
    pub(crate) fn choose_none(&mut self, cx: &mut Context<Self>) {
        self.chosen_harnesses = Some(Vec::new());
        cx.notify();
    }

    pub(crate) fn chosen_harnesses(&self) -> Option<&[HarnessId]> {
        self.chosen_harnesses.as_deref()
    }

    pub(crate) fn toggle_harness(
        &mut self,
        harness: HarnessId,
        preselected: &[HarnessId],
        cx: &mut Context<Self>,
    ) {
        let chosen = self
            .chosen_harnesses
            .get_or_insert_with(|| preselected.to_vec());
        if let Some(index) = chosen.iter().position(|candidate| *candidate == harness) {
            chosen.remove(index);
        } else {
            chosen.push(harness);
            chosen.sort();
        }
        cx.notify();
    }

    pub(crate) const fn session(&self) -> &SetupSession {
        &self.session
    }

    pub(crate) fn update_session<R>(
        &mut self,
        update: impl FnOnce(&mut SetupSession) -> R,
        cx: &mut Context<Self>,
    ) -> R {
        let was_complete = self.session.state() == SetupState::Complete;
        let result = update(&mut self.session);
        if !was_complete && self.session.state() == SetupState::Complete {
            self.record_ready_milestones(cx);
        }
        result
    }

    /// Setup just finished, so the next frame draws the ready screen. The frame callback is
    /// registered once the current update settles, because the window may be mid-update now.
    fn record_ready_milestones(&self, cx: &mut Context<Self>) {
        diagnostics::event(Milestone::SetupReadyRendered);
        let window = self.window;
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| {
                window.on_next_frame(|_, _| diagnostics::event(Milestone::AfterSetupReadyFrame));
            });
        });
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ToolChoices {
    pub(crate) detected: Vec<HarnessId>,
    pub(crate) chosen: Vec<HarnessId>,
}

impl ToolChoices {
    pub(crate) fn new(
        chosen: Option<&[HarnessId]>,
        detected: &[HarnessId],
        enabled: impl Fn(HarnessId) -> bool,
    ) -> Self {
        let detected: Vec<_> = HarnessId::BUILT_IN
            .into_iter()
            .filter(|harness| detected.contains(harness))
            .collect();
        let chosen = detected
            .iter()
            .copied()
            .filter(|harness| {
                chosen.map_or_else(|| enabled(*harness), |chosen| chosen.contains(harness))
            })
            .collect();
        Self { detected, chosen }
    }

    pub(crate) fn current(chosen: Option<&[HarnessId]>, cx: &mut App) -> Self {
        let detected = cx
            .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
            .map_or_default(|supervisor| {
                supervisor
                    .harness_availability()
                    .read(cx)
                    .read_model()
                    .harnesses
                    .iter()
                    .filter(|observation| observation.detected)
                    .map(|observation| observation.harness)
                    .collect::<Vec<_>>()
            });
        let configuration = desktop_app::preference_writer::load_setup(cx)
            .0
            .harness_configuration()
            .snapshot();
        Self::for_configuration(chosen, &detected, &configuration)
    }

    /// Before Setup is confirmed every detected harness that is not skills-only is pre-ticked;
    /// after it, the saved choice is.
    fn for_configuration(
        chosen: Option<&[HarnessId]>,
        detected: &[HarnessId],
        configuration: &engine::harness_catalog::HarnessConfigurationSnapshot,
    ) -> Self {
        Self::new(chosen, detected, |harness| {
            if configuration.confirmed {
                configuration.is_enabled_for_detection(harness, true)
            } else {
                engine::harness_catalog::suggested_for_setup(harness, true)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use domain::harness::HarnessId::{ClaudeCode, Codex, Cursor, Gemini};
    use engine::harness_catalog::HarnessConfigurationSnapshot;

    #[test]
    fn setup_pre_ticks_detected_harnesses_until_a_choice_is_saved() {
        let detected = [ClaudeCode, Cursor, Gemini];
        for ((confirmed, saved), pre_ticked) in [
            ((false, vec![]), vec![ClaudeCode, Cursor]),
            ((false, vec![Gemini]), vec![ClaudeCode, Cursor]),
            ((true, vec![Cursor, Gemini]), vec![Cursor, Gemini]),
            ((true, vec![]), vec![]),
        ] {
            let configuration = HarnessConfigurationSnapshot {
                confirmed,
                enabled_harnesses: saved.clone(),
            };
            assert_eq!(
                ToolChoices::for_configuration(None, &detected, &configuration).chosen,
                pre_ticked,
                "confirmed {confirmed}, saved {saved:?}"
            );
        }
    }

    #[test]
    fn tools_offer_what_is_on_this_mac_preselecting_what_is_enabled() {
        let choices = ToolChoices::new(None, &[Cursor, ClaudeCode], |harness| harness != Cursor);
        assert_eq!(choices.detected, [ClaudeCode, Cursor]);
        assert_eq!(choices.chosen, [ClaudeCode]);
        let picked = ToolChoices::new(Some(&[Cursor, Codex]), &[ClaudeCode, Cursor], |_| true);
        assert_eq!(
            picked.chosen,
            [Cursor],
            "only a tool on this Mac can be chosen"
        );
    }

    #[test]
    fn steps_run_in_order_and_skip_what_does_not_apply() {
        use SetupStep::{Agents, Ready, Review, Sources, Tools};
        let all = StepPlan {
            review: true,
            sources: true,
            agents: true,
        };
        assert_eq!(all.steps(), [Tools, Review, Sources, Agents, Ready]);
        assert_eq!(all.next(Tools), Review);
        assert_eq!(all.next(Review), Sources);
        assert_eq!(all.next(Sources), Agents);
        assert_eq!(all.next(Agents), Ready);
        assert_eq!(all.previous(Agents), Some(Sources));
        assert_eq!(all.previous(Sources), Some(Review));
        assert_eq!(all.previous(Tools), None);
        assert_eq!((all.number(Tools), all.count()), (1, 5));
        assert_eq!((all.number(Ready), all.count()), (5, 5));
        assert_eq!(all.saving_step(), Review);

        // Harness detected, no bundled CLI: Agents is skipped.
        let no_cli = StepPlan {
            review: true,
            sources: true,
            agents: false,
        };
        assert_eq!(no_cli.steps(), [Tools, Review, Sources, Ready]);
        assert_eq!(no_cli.saving_step(), Review);
        assert_eq!(no_cli.next(Sources), Ready);
        assert_eq!(no_cli.previous(Ready), Some(Sources));
        assert_eq!((no_cli.number(Ready), no_cli.count()), (4, 4));

        // No harness on this Mac: Review, Sources and Agents are skipped (2 steps: Tools → Ready).
        let none = StepPlan {
            review: false,
            sources: false,
            agents: false,
        };
        assert_eq!(none.steps(), [Tools, Ready]);
        assert_eq!(none.saving_step(), Tools);
        assert_eq!(none.next(Tools), Ready);
        assert_eq!(none.previous(Ready), Some(Tools));
        assert_eq!((none.number(Tools), none.count()), (1, 2));
        assert_eq!((none.number(Ready), none.count()), (2, 2));
    }

    use super::*;
    use desktop_app::setup::{SetupAction, SetupScanSummary};
    use gpui::AppContext as _;

    #[test]
    fn setup_states_advance_to_completion() {
        let mut session = SetupSession::restored(false, false);
        assert_eq!(session.state(), SetupState::Scanning);
        assert_eq!(session.primary_action(), None);

        session.receive_scan(
            Some(desktop_app::setup::fixtures::agent_scan("agent")),
            Ok(SetupScanSummary {
                found_count: 1,
                safe_to_add_count: 1,
                ..SetupScanSummary::default()
            }),
        );
        assert!(session.begin_auto_adoption().is_some());
        assert_eq!(session.state(), SetupState::Adopting);
        assert_eq!(session.primary_action(), None);
        assert_eq!(
            session
                .adoption_progress()
                .map(crate::routes::setup::setup_presenters::adoption_progress_label),
            Some("Adding your resources".to_owned())
        );

        session.finish_auto_adoption_batch(
            session.current_adoption_batch(),
            &["agent".into()],
            Ok(desktop_app::setup::SetupAdoptionOutcome {
                remaining_review_count: 0,
                failed_candidates: Vec::new(),
            }),
        );
        assert_eq!(session.state(), SetupState::Complete);
        assert_eq!(session.primary_action(), Some(SetupAction::ReturnToLibrary));
        assert!(session.adoption_progress().is_none());

        session.fail_scan();
        assert_eq!(session.state(), SetupState::Error);
        assert_eq!(session.primary_action(), Some(SetupAction::Retry));
    }

    #[gpui::test]
    fn a_first_run_adds_nothing_until_the_choices_are_confirmed(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let route = cx.update(|window, cx| {
            cx.new(|cx| SetupRoute::new(SetupPreferences::default(), window, cx))
        });
        route.update(cx, |route, cx| {
            let started = route.update_session(
                |session| {
                    session.receive_scan(
                        Some(desktop_app::setup::fixtures::agent_scan("agent")),
                        Ok(SetupScanSummary {
                            found_count: 1,
                            safe_to_add_count: 1,
                            ..SetupScanSummary::default()
                        }),
                    );
                    session.begin_auto_adoption().is_some()
                },
                cx,
            );
            assert!(!started, "nothing is added before the choices");
            assert_eq!(route.session().state(), SetupState::Ready);
            let started = route.update_session(
                |session| {
                    session.confirm_choices();
                    session.begin_auto_adoption().is_some()
                },
                cx,
            );
            assert!(started, "the confirmed choices start adding");
        });
    }

    #[gpui::test]
    fn completing_setup_schedules_the_ready_frame_milestone(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let route = cx.update(|window, cx| {
            cx.new(|cx| SetupRoute::new(SetupPreferences::default(), window, cx))
        });
        route.update(cx, |route, cx| {
            route.update_session(
                |session| session.receive_scan(None, Ok(SetupScanSummary::default())),
                cx,
            );
            assert!(route.update_session(SetupSession::complete_without_resources, cx));
        });
        cx.run_until_parked();
        assert_eq!(cx.update(Window::simulate_next_frame), 1);

        route.update(cx, |route, cx| {
            route.update_session(SetupSession::complete_without_resources, cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.update(Window::simulate_next_frame), 0);
    }

    fn left_at(confirmed: bool, step: SavedSetupStep) -> SetupPreferences {
        let mut preferences = SetupPreferences::default();
        preferences.mark_seen();
        preferences.set_harness_configuration(confirmed, 1);
        preferences.set_setup_step(step);
        preferences
    }

    #[test]
    fn an_unfinished_setup_resumes_at_its_saved_step() {
        use SetupStep::{Agents, Ready, Sources, Tools};
        for ((confirmed, saved), expected) in [
            ((true, SavedSetupStep::Tools), Tools),
            ((true, SavedSetupStep::Sources), Sources),
            ((true, SavedSetupStep::Agents), Agents),
            ((true, SavedSetupStep::Ready), Ready),
            ((false, SavedSetupStep::Sources), Tools),
        ] {
            assert_eq!(
                SetupStep::resumed(left_at(confirmed, saved)),
                expected,
                "confirmed {confirmed}, saved {saved:?}"
            );
        }
    }

    #[test]
    fn a_step_that_no_longer_applies_falls_forward() {
        use SetupStep::{Agents, Ready, Sources, Tools};
        let plan = |sources, agents| StepPlan {
            review: true,
            sources,
            agents,
        };
        for ((sources, agents, step), shown) in [
            ((true, true, Sources), Sources),
            ((false, true, Sources), Agents),
            ((false, false, Sources), Ready),
            ((true, false, Agents), Ready),
            ((true, true, Agents), Agents),
            ((false, false, Tools), Tools),
            ((false, false, Ready), Ready),
        ] {
            assert_eq!(
                plan(sources, agents).applicable(step),
                shown,
                "sources {sources}, agents {agents}, {step:?}"
            );
        }
    }

    #[gpui::test]
    fn a_resumed_setup_opens_at_its_step(cx: &mut gpui::TestAppContext) {
        use SetupStep::{Agents, Ready, Sources, Tools};
        let cx = cx.add_empty_window();
        for ((confirmed, saved), step, awaiting, rerun) in [
            ((false, SavedSetupStep::Tools), Tools, true, false),
            // The harnesses are on: adding goes on, and Setup can only be cancelled.
            ((true, SavedSetupStep::Tools), Tools, false, true),
            ((true, SavedSetupStep::Sources), Sources, false, false),
            ((true, SavedSetupStep::Agents), Agents, false, false),
            ((true, SavedSetupStep::Ready), Ready, false, false),
        ] {
            let route = cx.update(|window, cx| {
                cx.new(|cx| SetupRoute::new(left_at(confirmed, saved), window, cx))
            });
            route.read_with(cx, |route, _| {
                assert_eq!(route.step(), step);
                assert_eq!(route.session().awaiting_choices(), awaiting, "{step:?}");
                assert_eq!(route.is_rerun(), rerun, "{step:?}");
                assert_eq!(route.reopened_when_complete(), rerun, "{step:?}");
                assert_eq!(route.session().state(), SetupState::Scanning, "{step:?}");
            });
        }
        let route = cx.update(|window, cx| {
            cx.new(|cx| SetupRoute::new(SetupPreferences::default(), window, cx))
        });
        route.update(cx, |route, cx| route.set_step(Sources, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| desktop_app::preference_writer::load_setup(cx)
                .0
                .setup_step()),
            SavedSetupStep::Sources
        );
    }
}
