//! The Kitling guide: how the app works, in five short parts. The sidebar's Help and Help ›
//! Kitling Guide open it.

use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::sheet_footer::sheet_footer;
use gpui::{App, Role, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, v_flex};

pub(crate) const TITLE: &str = "How Kitling works";

const PARTS: [(&str, &str); 5] = [
    (
        "Choose your harnesses",
        "Kitling delivers your Library to the AI harnesses you turn on. Change them any time in \
         Settings › Harnesses.",
    ),
    (
        "Add skills, agents and commands",
        "Press + to write one, or find one in Discover. Each harness gets the kinds it takes.",
    ),
    (
        "Edit in one place",
        "Change something in Kitling and your harnesses get the change. If one keeps a version \
         of its own, Kitling leaves it alone and tells you.",
    ),
    (
        "Reuse prompts and contexts",
        "Open one and choose Use in… to copy what your harness needs.",
    ),
    (
        "Find anything",
        "Press ⌘K to search your Library, pages and settings.",
    ),
];

/// Opens the guide with Done focused, so Return closes it.
pub(crate) fn open(window: &Window, cx: &mut App) {
    let done = cx.focus_handle();
    let footer_done = done.clone();
    let spec = crate::shell::native_sheet::NativeSheetSpec::new(
        TITLE,
        gpui::size(px(480.), px(520.)),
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
        .children(PARTS.iter().enumerate().map(|(index, (title, text))| {
            v_flex()
                .id(("guide-part", index))
                .test_support()
                .role(Role::Group)
                .aria_label(format!("{title}. {text}"))
                .gap_0p5()
                .text_sm()
                .child(div().font_weight(gpui::FontWeight::MEDIUM).child(*title))
                .child(div().text_color(cx.theme().muted_foreground).child(*text))
        }))
}
