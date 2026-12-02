//! Draws the Run popover (E5) anchored to Run eval, the stale line and its Run again, and
//! Change model beside a refused model. Every word is already in
//! [`super::run_popover::RunPopover`]; rendering formats nothing.

use std::rc::Rc;

use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::status::{muted_line, text_line};
use gpui::{
    AnyElement, App, Context, FontWeight, IntoElement, Role, SharedString, WeakEntity, div,
    prelude::*, px,
};
use gpui_base::{RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, checkbox::Checkbox, h_flex, popover::Popover, v_flex,
};

use super::evals_presenters as copy;
use super::evals_view::{EvalsView, RUN_POPOVER_CONTEXT};
use super::model_picker::ModelPicker;
use super::run_popover::{self, HarnessRow, PopoverAction, RunPopover};
use crate::actions::ConfirmRunPopover;

/// The popover's width.
const POPOVER_WIDTH: f32 = 440.;
/// The label column of its rows.
const ROW_LABEL_WIDTH: f32 = 100.;

impl EvalsView {
    /// Run eval: the button that opens the Run popover, or the disabled button while nothing
    /// can run (another run is going, or no version to test).
    pub(super) fn render_run_action(&self, cx: &Context<Self>) -> AnyElement {
        let button = app_button("evals-run", ButtonRole::Primary)
            .label(copy::RUN)
            .icon(Icon::empty().path(crate::features::sidebar::EVALS_ICON_PATH));
        if !self.can_run(cx) {
            return button.disabled(true).into_any_element();
        }
        let view = cx.weak_entity();
        let toggled = view.clone();
        let model = self.run_popover.as_ref().map(|open| Rc::clone(&open.model));
        Popover::new("evals-run-popover")
            .open(self.run_popover.is_some())
            .anchor(gpui::Anchor::TopRight)
            // While a harness's model picker is open over it, a click outside closes the
            // picker first, not the popover the picker belongs to.
            .overlay_closable(!self.run_picker_open)
            .on_open_change(move |open, _, cx| {
                let _ = toggled.update(cx, |view, cx| {
                    if !*open {
                        view.close_run_popover(cx);
                    } else if view.run_popover.is_none() {
                        view.run_selected(cx);
                    }
                });
            })
            .trigger(button)
            // Focus moves into the body, where Return starts the primary button.
            .track_focus(&self.run_popover_focus)
            .content({
                let focus = self.run_popover_focus.clone();
                move |_, _, cx| {
                    model.as_ref().map_or_else(
                        || div().into_any_element(),
                        |model| popover_content(model, &view, &focus, cx),
                    )
                }
            })
            .into_any_element()
    }

    /// The stale line under the result, with Run again (which opens the popover).
    pub(super) fn render_stale(
        &self,
        stale: &(SharedString, SharedString),
        cx: &Context<Self>,
    ) -> AnyElement {
        h_flex()
            .id("evals-stale")
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(text_line("evals-stale-line", stale.0.clone()))
            .child(
                app_button("evals-stale-run-again", ButtonRole::Neutral)
                    .label(stale.1.clone())
                    .disabled(!self.can_run(cx))
                    .on_click(cx.listener(|this, _, _, cx| this.run_selected(cx))),
            )
            .into_any_element()
    }

    /// A run's notice; beside a refused model, Change model.
    pub(super) fn render_notice(&self, notice: SharedString, cx: &Context<Self>) -> AnyElement {
        let refused_here = self
            .refused
            .as_ref()
            .is_some_and(|(resource_id, _)| self.selected_resource() == Some(resource_id));
        if !refused_here {
            return muted_line("evals-run-notice", notice, cx).into_any_element();
        }
        h_flex()
            .id("evals-run-refused")
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(text_line("evals-run-notice", notice))
            .child(
                app_button("evals-change-model", ButtonRole::Neutral)
                    .label(run_popover::CHANGE_MODEL)
                    .disabled(!self.can_run(cx))
                    .on_click(cx.listener(|this, _, _, cx| this.change_model(cx))),
            )
            .into_any_element()
    }
}

/// A row of the popover: its label, then its options.
fn row(label: &'static str, body: impl IntoElement, cx: &App) -> AnyElement {
    h_flex()
        .gap_3()
        .items_start()
        .child(
            div()
                .w(px(ROW_LABEL_WIDTH))
                .flex_none()
                .pt_1()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(body))
        .into_any_element()
}

fn popover_content(
    model: &RunPopover,
    view: &WeakEntity<EvalsView>,
    focus: &gpui::FocusHandle,
    cx: &App,
) -> AnyElement {
    let confirm = view.clone();
    let mut body = v_flex()
        .id("evals-run-popover-body")
        .test_support()
        .track_focus(focus)
        .key_context(RUN_POPOVER_CONTEXT)
        .on_action(move |_: &ConfirmRunPopover, _, cx| {
            let _ = confirm.update(cx, EvalsView::confirm_run_popover);
        })
        .w(px(POPOVER_WIDTH))
        .gap_3()
        .child(
            div()
                .id("evals-run-popover-title")
                .test_support()
                .role(Role::Heading)
                .aria_label(model.title.clone())
                .font_weight(FontWeight::SEMIBOLD)
                .child(model.title.clone()),
        );
    if let Some(finishing) = &model.finishing {
        body = body.child(text_line("evals-run-popover-finishing", finishing.clone()));
    }
    if !model.depths.is_empty() {
        body = body.child(row(
            run_popover::TRIALS_ROW,
            depth_choices(model, view, cx),
            cx,
        ));
    }
    if !model.cases.is_empty() {
        body = body.child(row(
            run_popover::CASES_ROW,
            case_choices(model, view, cx),
            cx,
        ));
    }
    if let [only] = model.harnesses.as_slice()
        && only.picker.is_some()
    {
        // One harness to run in: its model picker alone, no checkbox to untick.
        body = body.child(row(
            run_popover::RUN_IN_ROW,
            single_harness(only, view, cx),
            cx,
        ));
    } else if !model.harnesses.is_empty() {
        let harnesses = v_flex().gap_1().children(
            model
                .harnesses
                .iter()
                .map(|harness| harness_row(harness, view, cx)),
        );
        body = body.child(row(run_popover::RUN_IN_ROW, harnesses, cx));
    }
    if let Some(compare) = &model.compare {
        body = body.child(row(
            run_popover::COMPARE_ROW,
            text_line("evals-run-popover-compare", compare.clone()),
            cx,
        ));
    }
    body = body.children(model.notes.iter().enumerate().map(|(index, note)| {
        text_line(("evals-run-popover-note", index), note.clone()).into_any_element()
    }));
    body = body.child(div().h(px(1.)).bg(cx.theme().border));
    if let Some(estimate) = &model.estimate {
        body = body.child(
            text_line("evals-run-popover-estimate", estimate.clone())
                .font_weight(FontWeight::SEMIBOLD),
        );
    }
    body = body.children(model.details.iter().enumerate().map(|(index, detail)| {
        muted_line(("evals-run-popover-detail", index), detail.clone(), cx).into_any_element()
    }));
    body.child(buttons(model, view)).into_any_element()
}

fn depth_choices(model: &RunPopover, view: &WeakEntity<EvalsView>, cx: &App) -> AnyElement {
    RadioGroup::new("evals-run-popover-depth")
        .aria_label(run_popover::TRIALS_ROW)
        .flex()
        .flex_col()
        .gap_1()
        .children(model.depths.iter().enumerate().map(|(index, option)| {
            let (view, depth) = (view.clone(), option.value);
            choice(
                ("evals-run-popover-depth-option", index),
                option.label.clone(),
                option.selected,
                false,
                cx,
            )
            // Selected by its active background, not a brand-colored outline (DESIGN.md).
            .border_color(cx.theme().border)
            .px_2()
            .py_1()
            .child(option.label.clone())
            .on_change(move |_, _, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.change_run_choices(|choices| choices.depth = depth, cx);
                });
            })
        }))
        .into_any_element()
}

fn case_choices(model: &RunPopover, view: &WeakEntity<EvalsView>, cx: &App) -> AnyElement {
    RadioGroup::new("evals-run-popover-cases")
        .aria_label(run_popover::CASES_ROW)
        .flex()
        .flex_col()
        .gap_1()
        .children(model.cases.iter().enumerate().map(|(index, option)| {
            let (view, cases) = (view.clone(), option.value);
            choice(
                ("evals-run-popover-cases-option", index),
                option.label.clone(),
                option.selected,
                false,
                cx,
            )
            .border_color(cx.theme().border)
            .px_2()
            .py_1()
            .child(option.label.clone())
            .on_change(move |_, _, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.change_run_choices(|choices| choices.cases = cases, cx);
                });
            })
        }))
        .into_any_element()
}

/// The only harness a run can go in: its mark and name, then its model picker, whose button says
/// where the model comes from ("Haiku 5.5 · Medium (default)").
fn single_harness(row: &HarnessRow, view: &WeakEntity<EvalsView>, cx: &App) -> AnyElement {
    let harness = row.harness;
    let wire = harness.wire_value();
    let picker = row.picker.clone().map(|picker| {
        let (chosen, opened) = (view.clone(), view.clone());
        let label = picker.single_label();
        ModelPicker::new(
            SharedString::from(format!("evals-run-popover-model-{wire}")),
            harness,
            picker.catalog,
            picker.value,
            Rc::new(move |value, _, cx| {
                let _ = chosen.update(cx, |view, cx| {
                    view.choose_run_model(harness, &value, cx);
                });
            }),
        )
        .label(label)
        .without_other()
        .anchor(gpui::Anchor::TopLeft)
        .small()
        .on_open_change(Rc::new(move |open, _, cx| {
            let _ = opened.update(cx, |view, cx| view.set_run_picker_open(open, cx));
        }))
    });
    h_flex()
        .id(SharedString::from(format!(
            "evals-run-popover-harness-{wire}"
        )))
        .gap_2()
        .items_center()
        .flex_wrap()
        .child(
            h_flex()
                .gap_1()
                .pt_0p5()
                .child(crate::features::harness_icons::icon_with_size(
                    harness,
                    cx.theme().mode.is_dark(),
                    px(14.),
                ))
                .child(row.name.clone()),
        )
        .children(picker)
        .into_any_element()
}

/// A harness: its checkbox and, while ticked, its model picker and where its model comes from.
fn harness_row(row: &HarnessRow, view: &WeakEntity<EvalsView>, cx: &App) -> AnyElement {
    let harness = row.harness;
    let wire = harness.wire_value();
    let tick = view.clone();
    let checkbox = Checkbox::new(SharedString::from(format!("evals-run-popover-tick-{wire}")))
        .label(row.name.clone())
        .checked(row.ticked)
        .on_click(move |ticked, _, cx| {
            let ticked = *ticked;
            let _ = tick.update(cx, |view, cx| {
                view.change_run_choices(
                    |choices| {
                        if let Some(choice) = choices
                            .harnesses
                            .iter_mut()
                            .find(|choice| choice.harness == harness)
                        {
                            choice.ticked = ticked;
                        }
                    },
                    cx,
                );
            });
        });
    let picker = row.picker.clone().map(|picker| {
        let (chosen, opened) = (view.clone(), view.clone());
        h_flex()
            .gap_2()
            .items_center()
            .child(
                ModelPicker::new(
                    SharedString::from(format!("evals-run-popover-model-{wire}")),
                    harness,
                    picker.catalog,
                    picker.value,
                    Rc::new(move |value, _, cx| {
                        let _ = chosen.update(cx, |view, cx| {
                            view.choose_run_model(harness, &value, cx);
                        });
                    }),
                )
                .label(picker.label)
                .without_other()
                .anchor(gpui::Anchor::TopLeft)
                .small()
                .on_open_change(Rc::new(move |open, _, cx| {
                    let _ = opened.update(cx, |view, cx| view.set_run_picker_open(open, cx));
                })),
            )
            .children(picker.source.map(|source| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(source)
            }))
    });
    h_flex()
        .gap_2()
        .items_center()
        .flex_wrap()
        .child(checkbox)
        .children(picker)
        .into_any_element()
}

/// Cancel and Run N trials; up to date, the line, Run again and Done.
fn buttons(model: &RunPopover, view: &WeakEntity<EvalsView>) -> AnyElement {
    let (cancel, primary) = (view.clone(), view.clone());
    match &model.action {
        PopoverAction::Run { label, enabled } => h_flex()
            .gap_2()
            .justify_end()
            .child(
                app_button("evals-run-popover-cancel", ButtonRole::Neutral)
                    .label(run_popover::CANCEL)
                    .on_click(move |_, _, cx| {
                        let _ = cancel.update(cx, EvalsView::close_run_popover);
                    }),
            )
            .child(
                app_button("evals-run-popover-start", ButtonRole::Primary)
                    .label(label.clone())
                    .disabled(!enabled)
                    .on_click(move |_, _, cx| {
                        let _ = primary.update(cx, EvalsView::confirm_run_popover);
                    }),
            )
            .into_any_element(),
        PopoverAction::UpToDate { line, run_again } => v_flex()
            .gap_3()
            .child(text_line("evals-run-popover-up-to-date", line.clone()))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        app_button("evals-run-popover-run-again", ButtonRole::Neutral)
                            .label(run_again.clone())
                            .on_click(move |_, _, cx| {
                                let _ = cancel.update(cx, EvalsView::run_again);
                            }),
                    )
                    .child(
                        app_button("evals-run-popover-done", ButtonRole::Primary)
                            .label(run_popover::DONE)
                            .on_click(move |_, _, cx| {
                                let _ = primary.update(cx, EvalsView::confirm_run_popover);
                            }),
                    ),
            )
            .into_any_element(),
    }
}
