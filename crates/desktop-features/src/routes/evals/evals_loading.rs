//! The Evals page before its first read: the shape of the list, empty.

use super::evals_presenters as copy;
use super::evals_render::{
    INSPECTOR_MAX_WIDTH, OVERVIEW_LAST_RUN_WIDTH, OVERVIEW_RESULT_WIDTH, OVERVIEW_STATUS_WIDTH,
};
use super::evals_view::EvalsView;
use desktop_ui::tokens;
use gpui::{AnyElement, App, IntoElement, Role, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, h_flex, skeleton::Skeleton, v_flex};

impl EvalsView {
    fn render_loading_row(index: usize, width: f32, compact: bool, cx: &App) -> AnyElement {
        let base = div().w_full().px_4().py_3().when(index > 0, |this| {
            this.border_t_1().border_color(cx.theme().border)
        });
        if compact {
            return base
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(Skeleton::new().w(px(width)).h_4())
                        .child(Skeleton::new().secondary().w(px(120.)).h_3p5()),
                )
                .into_any_element();
        }
        base.child(
            h_flex()
                .w_full()
                .gap_4()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Skeleton::new().w(px(width)).h_4()),
                )
                .child(
                    div()
                        .w(px(OVERVIEW_STATUS_WIDTH))
                        .flex_none()
                        .child(Skeleton::new().secondary().w(px(108.)).h_4()),
                )
                .child(
                    div()
                        .w(px(OVERVIEW_RESULT_WIDTH))
                        .flex_none()
                        .child(Skeleton::new().secondary().w(px(64.)).h_4()),
                )
                .child(
                    div()
                        .w(px(OVERVIEW_LAST_RUN_WIDTH))
                        .flex_none()
                        .child(Skeleton::new().secondary().w(px(68.)).h_3p5()),
                ),
        )
        .into_any_element()
    }

    pub(super) fn render_loading(compact: bool, cx: &App) -> AnyElement {
        const ROW_NAME_WIDTHS: [f32; 5] = [148., 116., 172., 132., 160.];
        let rows = ROW_NAME_WIDTHS
            .into_iter()
            .enumerate()
            .map(|(index, width)| Self::render_loading_row(index, width, compact, cx));
        v_flex()
            .id("evals-loading")
            .test_support()
            .role(Role::Status)
            .aria_label(copy::LOADING)
            .w_full()
            .max_w(px(INSPECTOR_MAX_WIDTH))
            .px(px(tokens::PAGE_GUTTER))
            .py_6()
            .gap_4()
            .child(
                h_flex()
                    .gap_2()
                    .children([64., 124., 82.].into_iter().map(|width| {
                        Skeleton::new()
                            .secondary()
                            .w(px(width))
                            .h(px(28.))
                            .rounded(cx.theme().radius_lg)
                    })),
            )
            .child(
                v_flex()
                    .w_full()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().colors.list)
                    .when(!compact, |this| {
                        this.child(
                            h_flex()
                                .w_full()
                                .gap_4()
                                .px_4()
                                .py_2p5()
                                .border_b_1()
                                .border_color(cx.theme().border)
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Skeleton::new().secondary().w(px(36.)).h_3()),
                                )
                                .child(
                                    div()
                                        .w(px(OVERVIEW_STATUS_WIDTH))
                                        .flex_none()
                                        .child(Skeleton::new().secondary().w(px(44.)).h_3()),
                                )
                                .child(
                                    div()
                                        .w(px(OVERVIEW_RESULT_WIDTH))
                                        .flex_none()
                                        .child(Skeleton::new().secondary().w(px(44.)).h_3()),
                                )
                                .child(
                                    div()
                                        .w(px(OVERVIEW_LAST_RUN_WIDTH))
                                        .flex_none()
                                        .child(Skeleton::new().secondary().w(px(52.)).h_3()),
                                ),
                        )
                    })
                    .children(rows),
            )
            .into_any_element()
    }
}
