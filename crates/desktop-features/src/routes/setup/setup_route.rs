//! Setup's GPUI-owned progress, and the performance milestones of reaching the ready screen.

use desktop_app::diagnostics::{self, Milestone};
use desktop_app::setup::{SetupSession, SetupState};
use domain::harness::HarnessId;
use gpui::{AnyWindowHandle, App, Context, FocusHandle, Focusable, Window};

/// The steps of Setup, in order. The first holds the choices adding waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub(crate) enum SetupStep {
    /// Which harnesses share the Library.
    Tools,
    /// Optional: repositories and marketplaces to add plugins from.
    Sources,
    /// Optional: the command-line tool and connecting AI tools to Kitling.
    Agents,
    /// The Library being added, then ready.
    Ready,
}

/// Which of Setup's steps this run shows: a step that does not apply is not asked.
///
/// The plugin name is kept at its default (`kitling`, still editable in Settings), Sources is
/// shown only when at least one AI harness is detected, and Agents is shown only when a harness
/// is chosen and the bundled command-line tool is available.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StepPlan {
    /// At least one AI harness is detected on this Mac.
    pub(crate) sources: bool,
    /// A harness is chosen and the command-line tool is available, so there is one to connect.
    pub(crate) agents: bool,
}

impl StepPlan {
    /// The steps shown, in order.
    pub(crate) fn steps(self) -> Vec<SetupStep> {
        [
            Some(SetupStep::Tools),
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

    /// `step`'s position, from 1; a step this plan skips counts as the one before it.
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

    /// The step whose Continue saves the choices adding waits for.
    pub(crate) const fn saving_step(self) -> SetupStep {
        let _ = self;
        SetupStep::Tools
    }
}

/// GPUI-owned setup progress. Discovery and adoption remain in `SetupSession`.
pub struct SetupRoute {
    session: SetupSession,
    focus_handle: FocusHandle,
    /// The window Setup is shown in, which draws the ready screen the milestones time.
    window: AnyWindowHandle,
    step: SetupStep,
    /// The harnesses the person picked; `None` until they change the preselection, which is
    /// what the harnesses' current configuration enables.
    chosen_harnesses: Option<Vec<HarnessId>>,
    /// Setup was opened again after launch (Settings → Run setup again), so it can be left
    /// for where it was opened from.
    rerun: bool,
    /// Where Settings returned to when Setup was opened from it, so leaving Setup for Settings
    /// keeps that, not Setup, as Settings' way back.
    settings_return: Option<desktop_app::navigation::Route>,
}

/// Setup takes focus when the window opens on it, so its controls are keyboard-reachable first.
impl Focusable for SetupRoute {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SetupRoute {
    pub(crate) fn new(completed: bool, skipped: bool, window: &Window, cx: &Context<Self>) -> Self {
        let session = if completed || skipped {
            SetupSession::restored(completed, skipped)
        } else {
            SetupSession::first_run()
        };
        Self {
            session,
            focus_handle: cx.focus_handle(),
            window: window.window_handle(),
            step: if completed || skipped {
                SetupStep::Ready
            } else {
                SetupStep::Tools
            },
            chosen_harnesses: None,
            rerun: false,
            settings_return: None,
        }
    }

    pub(crate) const fn step(&self) -> SetupStep {
        self.step
    }

    pub(crate) fn set_step(&mut self, step: SetupStep, cx: &mut Context<Self>) {
        if self.step != step {
            self.step = step;
            cx.notify();
        }
    }

    /// Setup is shown again: it starts over at the first step, from the current configuration.
    pub(crate) fn restart_steps(&mut self, cx: &mut Context<Self>) {
        self.chosen_harnesses = None;
        self.rerun = true;
        self.set_step(SetupStep::Tools, cx);
        cx.notify();
    }

    /// Records where Settings returned to, when Setup is opened from Settings (`None` otherwise).
    pub(crate) const fn set_settings_return(
        &mut self,
        route: Option<desktop_app::navigation::Route>,
    ) {
        self.settings_return = route;
    }

    /// Where Settings returned to when Setup was opened from it.
    pub(crate) const fn settings_return(&self) -> Option<desktop_app::navigation::Route> {
        self.settings_return
    }

    /// Whether Setup was opened again rather than shown as the first run.
    pub(crate) const fn is_rerun(&self) -> bool {
        self.rerun
    }

    pub(crate) fn chosen_harnesses(&self) -> Option<&[HarnessId]> {
        self.chosen_harnesses.as_deref()
    }

    /// Turns `harness` on or off, starting from `preselected` the first time.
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

/// The built-in harnesses Setup offers, those on this Mac, and which are chosen.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ToolChoices {
    /// Built-in harnesses detected on this Mac, in presentation order.
    pub(crate) detected: Vec<HarnessId>,
    /// The chosen harnesses, always among `detected`.
    pub(crate) chosen: Vec<HarnessId>,
}

impl ToolChoices {
    /// The choices for `chosen` (the person's picks, or `None` for the preselection) given
    /// what is detected and what the current configuration enables.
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

    /// The choices on this Mac now, from the supervisor's detection and the saved
    /// configuration.
    pub(crate) fn current(chosen: Option<&[HarnessId]>, cx: &mut App) -> Self {
        let detected = cx
            .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
            .map(|supervisor| {
                supervisor
                    .harness_availability()
                    .read(cx)
                    .read_model()
                    .harnesses
                    .iter()
                    .filter(|observation| observation.detected)
                    .map(|observation| observation.harness)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let configuration = desktop_app::preference_writer::load_setup(cx)
            .0
            .harness_configuration()
            .snapshot();
        Self::new(chosen, &detected, |harness| {
            configuration.is_enabled_for_detection(harness, true)
        })
    }
}

#[cfg(test)]
mod tests {
    use domain::harness::HarnessId::{ClaudeCode, Codex, Cursor};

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

    /// Sources is shown only when a harness is detected, Agents only when a harness is chosen and
    /// the CLI is available; with no harness detected Setup is two steps (Tools → Ready).
    #[test]
    fn steps_run_in_order_and_skip_what_does_not_apply() {
        use SetupStep::{Agents, Ready, Sources, Tools};
        let all = StepPlan {
            sources: true,
            agents: true,
        };
        assert_eq!(all.steps(), [Tools, Sources, Agents, Ready]);
        assert_eq!(all.next(Tools), Sources);
        assert_eq!(all.next(Sources), Agents);
        assert_eq!(all.next(Agents), Ready);
        assert_eq!(all.previous(Agents), Some(Sources));
        assert_eq!(all.previous(Sources), Some(Tools));
        assert_eq!(all.previous(Tools), None);
        assert_eq!((all.number(Tools), all.count()), (1, 4));
        assert_eq!((all.number(Ready), all.count()), (4, 4));
        assert_eq!(all.saving_step(), Tools);

        // Harness detected, no bundled CLI: Agents is skipped.
        let no_cli = StepPlan {
            sources: true,
            agents: false,
        };
        assert_eq!(no_cli.steps(), [Tools, Sources, Ready]);
        assert_eq!(no_cli.saving_step(), Tools);
        assert_eq!(no_cli.next(Sources), Ready);
        assert_eq!(no_cli.previous(Ready), Some(Sources));
        assert_eq!((no_cli.number(Ready), no_cli.count()), (3, 3));

        // No harness on this Mac: Sources and Agents are skipped (2 steps: Tools → Ready).
        let none = StepPlan {
            sources: false,
            agents: false,
        };
        assert_eq!(none.steps(), [Tools, Ready]);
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

    /// Adding a found copy to the Library delivers it to every enabled harness, so on a first
    /// run nothing is added until the person has chosen the harnesses and the plugin name.
    #[gpui::test]
    fn a_first_run_adds_nothing_until_the_choices_are_confirmed(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let route = cx.update(|window, cx| cx.new(|cx| SetupRoute::new(false, false, window, cx)));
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

    /// Reaching Complete registers the one next-frame callback that records the frame after the
    /// ready screen; staying Complete registers no more.
    #[gpui::test]
    fn completing_setup_schedules_the_ready_frame_milestone(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let route = cx.update(|window, cx| cx.new(|cx| SetupRoute::new(false, false, window, cx)));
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
}
