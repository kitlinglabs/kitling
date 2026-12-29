//! Draws one trial step by step, beside the same trial of the version before, in place of the
//! inspector.

use super::evals_presenters::{self as copy, Inspector, TryColumn, TryModel};
use super::evals_render_parts::{pass_icon, render_step};
use super::evals_view::{EvalsView, TRY_VIEWER_CONTEXT};
use crate::actions::{CloseTry, NextTry, PreviousTry};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::{muted_line, status_line};
use desktop_ui::tokens;
use gpui::{
    AnyElement, App, Context, FontWeight, IntoElement, Role, SharedString, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, Disableable as _, IconName, h_flex, v_flex};

impl EvalsView {
    fn render_try_column(
        id: &'static str,
        heading: SharedString,
        column: Option<&TryColumn>,
        cx: &App,
    ) -> AnyElement {
        let body: Vec<AnyElement> = column.map_or_else(
            || {
                vec![
                    muted_line(
                        SharedString::from(format!("{id}-none")),
                        copy::NO_BASELINE_TRY,
                        cx,
                    )
                    .into_any_element(),
                ]
            },
            |column| {
                let (icon, tone) = pass_icon(column.passed);
                let mut lines = vec![
                    status_line(
                        SharedString::from(format!("{id}-outcome")),
                        column.outcome.clone(),
                        tone,
                        icon,
                        cx,
                    )
                    .into_any_element(),
                ];
                if column.steps.is_empty() {
                    lines.push(
                        muted_line(
                            SharedString::from(format!("{id}-no-steps")),
                            copy::NO_STEPS,
                            cx,
                        )
                        .into_any_element(),
                    );
                }
                lines.extend(
                    column
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(index, step)| render_step(id, index, step, cx)),
                );
                lines
            },
        );
        v_flex()
            .id(id)
            .test_support()
            .role(Role::Group)
            .aria_label(heading.clone())
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(heading))
            .children(body)
            .into_any_element()
    }

    fn render_try_toolbar(&self, tries: &TryModel, index: usize, cx: &Context<Self>) -> AnyElement {
        let total = tries.current.len();
        self.window_drag
            .apply(h_flex().id("evals-try-toolbar"))
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .px(px(tokens::PAGE_GUTTER))
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                heading("evals-try-title", tries.title.clone(), 2)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .when(total > 1, |this| {
                this.child(
                    app_button("evals-try-previous", ButtonRole::Neutral)
                        .icon(IconName::ChevronLeft)
                        .accessibility_label(copy::PREVIOUS_TRY)
                        .disabled(index == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.move_try(-1, cx))),
                )
                .child(div().text_sm().child(copy::try_position(index, total)))
                .child(
                    app_button("evals-try-next", ButtonRole::Neutral)
                        .icon(IconName::ChevronRight)
                        .accessibility_label(copy::NEXT_TRY)
                        .disabled(index + 1 >= total)
                        .on_click(cx.listener(|this, _, _, cx| this.move_try(1, cx))),
                )
            })
            .child(
                app_button("evals-try-close", ButtonRole::Neutral)
                    .label(copy::CLOSE)
                    .on_click(cx.listener(|this, _, window, cx| this.close_try(window, cx))),
            )
            .into_any_element()
    }

    fn render_try_body(
        inspector: &Inspector,
        tries: &TryModel,
        index: usize,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let prompt = tries.prompt.clone().map(|prompt| {
            v_flex()
                .id("evals-try-case")
                .test_support()
                .role(Role::Group)
                .aria_label(copy::PROMPT)
                .gap_1()
                .child(muted_line(
                    ("evals-try-prompt-label", index),
                    copy::PROMPT,
                    cx,
                ))
                .child(
                    div()
                        .id("evals-try-prompt")
                        .test_support()
                        .role(Role::Label)
                        .aria_label(prompt.clone())
                        .p_3()
                        .rounded(theme.radius)
                        .bg(theme.secondary)
                        .child(prompt),
                )
                .children(
                    tries
                        .criterion
                        .clone()
                        .map(|criterion| muted_line("evals-try-criterion", criterion, cx)),
                )
        });
        let columns = h_flex()
            .items_start()
            .gap_6()
            .child(Self::render_try_column(
                "evals-try-current",
                inspector.this_version.clone(),
                tries.current.get(index),
                cx,
            ))
            .when(!tries.baseline.is_empty(), |this| {
                this.child(Self::render_try_column(
                    "evals-try-baseline",
                    inspector.baseline.clone(),
                    tries.baseline.get(index),
                    cx,
                ))
            });
        div()
            .id("evals-try-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .px(px(tokens::PAGE_GUTTER))
                    .py_5()
                    .gap_5()
                    .children(prompt)
                    .child(columns),
            )
            .into_any_element()
    }

    pub(super) fn render_try_viewer(
        &self,
        inspector: &Inspector,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let viewer = self.viewer?;
        let tries = inspector.tries.get(viewer.comparison)?;
        let theme = cx.theme();
        Some(
            v_flex()
                .id("evals-try-viewer")
                .test_support()
                .role(Role::Dialog)
                .aria_label(tries.title.clone())
                .key_context(TRY_VIEWER_CONTEXT)
                .track_focus(&self.viewer_focus)
                .on_action(cx.listener(|this, _: &PreviousTry, _, cx| this.move_try(-1, cx)))
                .on_action(cx.listener(|this, _: &NextTry, _, cx| this.move_try(1, cx)))
                .on_action(cx.listener(|this, _: &CloseTry, window, cx| {
                    this.close_try(window, cx);
                }))
                .absolute()
                .inset_0()
                .bg(theme.background)
                .child(self.render_try_toolbar(tries, viewer.index, cx))
                .child(Self::render_try_body(inspector, tries, viewer.index, cx))
                .child(
                    div()
                        .px(px(tokens::PAGE_GUTTER))
                        .py_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(muted_line(
                            "evals-transcripts-note",
                            copy::TRANSCRIPTS_NOTE,
                            cx,
                        )),
                )
                .into_any_element(),
        )
    }
}
