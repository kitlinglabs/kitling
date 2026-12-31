//! The Kitling guide: how the app works, in four short lines. The sidebar's Help and Help ›
//! Kitling Guide open it.

use desktop_ui::primitives::button::{ButtonRole, QUICK_OPEN_ICON_PATH, button as app_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::sheet_footer::sheet_footer;
use gpui::{App, Role, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, Icon, IconName, h_flex, v_flex};

pub(crate) const TITLE: &str = "How Kitling works";

fn lines() -> [(Icon, &'static str); 4] {
    [
        (
            Icon::new(IconName::Settings),
            "Your Library goes to every AI harness you turn on.",
        ),
        (
            Icon::new(IconName::Plus),
            "Press + to write a skill, or find one in Discover.",
        ),
        (
            Icon::new(IconName::RefreshCw),
            "Edit in Kitling, and your harnesses get the change.",
        ),
        (
            Icon::empty().path(QUICK_OPEN_ICON_PATH),
            "Press ⌘K to find anything.",
        ),
    ]
}

/// Opens the guide with Done focused, so Return closes it.
pub(crate) fn open(window: &Window, cx: &mut App) {
    let done = cx.focus_handle();
    let footer_done = done.clone();
    let spec = crate::shell::native_sheet::NativeSheetSpec::new(
        TITLE,
        gpui::size(px(440.), px(260.)),
        |_, cx| body(cx).into_any_element(),
    )
    .id("guide-sheet")
    .no_header()
    .scrollable_body(true)
    .footer(move |_, _| {
        sheet_footer()
            .child(div().flex_1())
            .child(
                app_button("guide-done", ButtonRole::Primary)
                    .label("Done")
                    .track_focus(&footer_done)
                    .on_click(|_, window, _| window.remove_window()),
            )
            .into_any_element()
    })
    .on_ok(|_, _| true)
    .initial_focus(move |_, _| Some(done.clone()));
    let _ = crate::shell::native_sheet::open_native_sheet(window, cx, spec);
}

fn body(cx: &App) -> impl IntoElement {
    v_flex()
        .id("guide")
        .gap_4()
        .child(
            heading("guide-title", TITLE, 2)
                .text_base()
                .font_weight(gpui::FontWeight::SEMIBOLD),
        )
        .child(
            v_flex()
                .gap_3()
                .children(
                    lines()
                        .into_iter()
                        .enumerate()
                        .map(|(index, (icon, text))| {
                            h_flex()
                                .id(("guide-line", index))
                                .test_support()
                                .role(Role::Label)
                                .aria_label(text)
                                .gap_3()
                                .text_sm()
                                .child(
                                    icon.size_4()
                                        .flex_none()
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .child(div().min_w_0().child(text))
                        }),
                ),
        )
}
