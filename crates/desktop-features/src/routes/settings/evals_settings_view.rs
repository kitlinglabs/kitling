//! Settings › Evals: Set up evals' form in Settings mode ("New evals run on", "Drafting
//! and judging"), then Runs: trials at once per harness and the token budget per run. Every
//! change saves at once through [`preference_writer::set_eval_setup`]; its words are
//! [`super::evals_settings`]'s and Set up evals'.
//!
//! The budget saves when Return is pressed in its field or focus leaves it; a value that
//! doesn't read is not saved and says why under its row until the field is edited.

use std::num::NonZeroU64;

use desktop_app::preference_writer;
use desktop_app::supervisor::LibraryRequestHandle;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone, status_line};
use gpui::{
    App, Context, Entity, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    IconName, Sizable as _,
    input::{Input, InputEvent, InputState},
    menu::DropdownMenu as _,
    separator::Separator,
    v_flex,
};
use runtime::preferences::eval_setup::{EvalSetup, TrialsAtOnce};

use super::evals_settings::{
    self as copy, format_run_tokens, parse_run_tokens, settings_setup, trials_at_once_choices,
};
use crate::features::menu::checked_items;
use crate::features::settings_layout::{settings_panel, settings_row};
use crate::presenters::eval_setup_error;
use crate::routes::evals::eval_setup::SetupMode;
use crate::routes::evals::eval_setup_view::{EvalSetupEvent, EvalSetupView};
use crate::routes::settings::settings_view::settings_error;

pub(crate) struct EvalsSettingsView {
    setup: Entity<EvalSetupView>,
    trials_at_once: TrialsAtOnce,
    budget: Option<NonZeroU64>,
    budget_field: Option<(Entity<InputState>, Subscription)>,
    budget_problem: Option<(&'static str, String)>,
    error: Option<SharedString>,
    _setup_changed: Subscription,
    _setup_saved: Subscription,
}

impl EvalsSettingsView {
    pub(crate) fn new(
        request_handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) -> Self {
        let setup = cx.new(|cx| EvalSetupView::new(request_handle, SetupMode::Settings, cx));
        let changed = cx.subscribe(&setup, |view, _, event, cx| match event {
            EvalSetupEvent::Changed => view.save(cx),
            EvalSetupEvent::Saved => {}
        });
        let saved = cx.observe_global::<preference_writer::PreferenceWriter>(|view, cx| {
            let error = eval_setup_error(cx);
            if view.error != error {
                view.error = error;
                cx.notify();
            }
        });
        let mut view = Self {
            setup,
            trials_at_once: TrialsAtOnce::ONE,
            budget: None,
            budget_field: None,
            budget_problem: None,
            error: eval_setup_error(cx),
            _setup_changed: changed,
            _setup_saved: saved,
        };
        view.read_saved(cx);
        view
    }

    pub(crate) fn reload_saved(
        &mut self,
        request_handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        self.read_saved(cx);
        // The next render builds the field again from the saved budget.
        self.budget_field = None;
        self.setup
            .update(cx, |setup, cx| setup.reload_saved(request_handle, cx));
        cx.notify();
    }

    fn read_saved(&mut self, cx: &App) {
        let saved = preference_writer::current_eval_setup(cx).0;
        self.trials_at_once = saved
            .as_ref()
            .map_or(TrialsAtOnce::ONE, EvalSetup::trials_at_once);
        self.budget = saved.as_ref().and_then(EvalSetup::run_token_budget);
        self.budget_problem = None;
    }

    /// Saves what the page holds now; while the form can't make a setup (nothing ticked, a
    /// model missing), it shows why and saves nothing.
    fn save(&self, cx: &mut Context<Self>) {
        let (chosen, listed) = {
            let setup = self.setup.read(cx);
            (setup.chosen(cx), setup.listed())
        };
        let Some(chosen) = chosen else {
            self.setup.update(cx, |setup, cx| {
                setup.show_problems();
                cx.notify();
            });
            return;
        };
        let previous = preference_writer::current_eval_setup(cx).0;
        let setup = settings_setup(
            &chosen,
            &listed,
            previous.as_ref(),
            self.trials_at_once,
            self.budget,
        );
        if previous.as_ref() != Some(&setup) {
            preference_writer::set_eval_setup(setup, cx).detach();
        }
        cx.notify();
    }

    pub(crate) fn set_trials_at_once(
        &mut self,
        trials_at_once: TrialsAtOnce,
        cx: &mut Context<Self>,
    ) {
        self.trials_at_once = trials_at_once;
        self.save(cx);
    }

    fn budget_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.budget_field.is_some() {
            return;
        }
        let field = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(copy::NO_BUDGET)
                .default_value(format_run_tokens(self.budget))
        });
        let subscription =
            cx.subscribe_in(
                &field,
                window,
                |view, field, event, window, cx| match event {
                    // Typing clears the error once the text differs from what was refused.
                    InputEvent::Change => {
                        let typed = field.read(cx).value().to_string();
                        if view
                            .budget_problem
                            .as_ref()
                            .is_some_and(|(_, refused)| *refused != typed)
                        {
                            view.budget_problem = None;
                            cx.notify();
                        }
                    }
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        view.save_budget(window, cx);
                    }
                    InputEvent::Focus => {}
                },
            );
        self.budget_field = Some((field, subscription));
    }

    pub(crate) fn save_budget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.budget_field.as_ref().map(|(field, _)| field.clone()) else {
            return;
        };
        let typed = field.read(cx).value().to_string();
        match parse_run_tokens(&typed) {
            Err(problem) => {
                self.budget_problem = Some((problem, typed));
                cx.notify();
            }
            Ok(budget) => {
                self.budget_problem = None;
                self.budget = budget;
                field.update(cx, |field, cx| {
                    field.set_value(format_run_tokens(budget), window, cx);
                });
                self.save(cx);
            }
        }
    }

    fn render_trials(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let current = self.trials_at_once;
        let menu = app_button("settings-evals-trials-at-once", ButtonRole::Neutral)
            .label(current.get().to_string())
            .outline()
            .dropdown_caret(true)
            .accessibility_label(copy::TRIALS_AT_ONCE)
            .dropdown_menu(move |popup, _, _| {
                checked_items(
                    popup,
                    trials_at_once_choices(),
                    |choice| *choice == current,
                    |choice| choice.get().to_string(),
                    {
                        let view = view.clone();
                        move |choice, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.set_trials_at_once(choice, cx);
                            });
                        }
                    },
                )
            });
        settings_row(
            "settings-evals-trials",
            copy::TRIALS_AT_ONCE,
            copy::TRIALS_AT_ONCE_DETAIL,
            menu,
        )
    }

    fn render_budget(&self, cx: &Context<Self>) -> impl IntoElement {
        let field = self.budget_field.as_ref().map(|(field, _)| {
            Input::new(field)
                .aria_label(copy::TOKEN_BUDGET)
                .w(px(120.))
                .small()
        });
        let problem = self.budget_problem.as_ref().map(|(problem, _)| {
            div().px_1().child(status_line(
                "settings-evals-budget-error",
                SharedString::from(*problem),
                Tone::Error,
                IconName::TriangleAlert,
                cx,
            ))
        });
        v_flex()
            .gap_2()
            .child(settings_row(
                "settings-evals-budget",
                copy::TOKEN_BUDGET,
                copy::TOKEN_BUDGET_DETAIL,
                div().children(field),
            ))
            .children(problem)
    }
}

impl Render for EvalsSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.budget_field(window, cx);
        v_flex()
            .gap_6()
            .child(self.setup.clone())
            .child(
                settings_panel(copy::RUNS)
                    .child(self.render_trials(cx))
                    .child(Separator::horizontal())
                    .child(self.render_budget(cx)),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| settings_error("settings-evals-error", error)),
            )
    }
}

#[cfg(test)]
#[path = "evals_settings_view_tests.rs"]
mod tests;
