//! The window's one reading of where the person is with Setup ([`SetupStage`]), shared by the
//! sidebar footer, the empty pages and the notices so they never disagree.

use crate::preference_writer::{PreferenceWriter, load_setup};
use crate::supervisor::ApplicationSupervisor;
pub use engine::harness_catalog::SetupStage;
use engine::harness_catalog::{HarnessConfigurationSnapshot, harnesses_from_mask};
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription};

/// One per app; notifies only when the stage itself changes.
pub struct SetupStageModel {
    stage: SetupStage,
    _subscriptions: Vec<Subscription>,
}

struct SharedSetupStage(Entity<SetupStageModel>);

impl Global for SharedSetupStage {}

impl SetupStageModel {
    pub fn get(cx: &mut App) -> Entity<Self> {
        if let Some(shared) = cx.try_global::<SharedSetupStage>() {
            return shared.0.clone();
        }
        let model = cx.new(Self::new);
        cx.set_global(SharedSetupStage(model.clone()));
        model
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![cx.observe_global::<PreferenceWriter>(Self::refresh)];
        if let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() {
            let availability = supervisor.harness_availability().clone();
            subscriptions.push(cx.observe(&availability, |model, _, cx| model.refresh(cx)));
        }
        Self {
            stage: Self::read(cx),
            _subscriptions: subscriptions,
        }
    }

    #[must_use]
    pub const fn stage(&self) -> SetupStage {
        self.stage
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let stage = Self::read(cx);
        if stage != self.stage {
            self.stage = stage;
            cx.notify();
        }
    }

    fn read(cx: &mut App) -> SetupStage {
        let (preferences, _) = load_setup(cx);
        let saved = HarnessConfigurationSnapshot {
            confirmed: preferences.harness_configuration_confirmed,
            enabled_harnesses: harnesses_from_mask(preferences.enabled_harnesses_mask),
        };
        let found = cx
            .try_global::<ApplicationSupervisor>()
            .map_or_else(Vec::new, |supervisor| {
                supervisor
                    .harness_availability()
                    .read(cx)
                    .read_model()
                    .harnesses
                    .clone()
            });
        SetupStage::of(&saved, &found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preference_writer::{SetupPreferenceChange, change_setup};
    use gpui::TestAppContext;

    #[gpui::test]
    fn the_stage_follows_the_saved_choice(cx: &mut TestAppContext) {
        let model = cx.update(SetupStageModel::get);
        let notified = std::rc::Rc::new(std::cell::Cell::new(0));
        let counter = std::rc::Rc::clone(&notified);
        let _subscription =
            cx.update(|cx| cx.observe(&model, move |_, _| counter.set(counter.get() + 1)));
        assert_eq!(
            model.read_with(cx, |model, _| model.stage()),
            SetupStage::NotSetUp
        );
        let choose = |enabled_mask: u16, cx: &mut TestAppContext| {
            cx.update(|cx| {
                drop(change_setup(
                    SetupPreferenceChange::Harnesses {
                        confirmed: true,
                        enabled_mask,
                        offered_mask: 0,
                    },
                    cx,
                ));
            });
            cx.run_until_parked();
        };
        choose(0, cx);
        assert_eq!(
            model.read_with(cx, |model, _| model.stage()),
            SetupStage::LibraryOnly
        );
        choose(1, cx);
        assert_eq!(
            model.read_with(cx, |model, _| model.stage()),
            SetupStage::Delivering
        );
        choose(1, cx);
        assert_eq!(notified.get(), 2, "an unchanged stage does not notify");
        assert_eq!(cx.update(SetupStageModel::get), model, "one model per app");
    }
}
