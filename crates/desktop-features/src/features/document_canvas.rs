//! The document page: one open canvas with no toolbar bar over it. A title with its actions
//! beside it, a bar of metadata, a hairline, then the document, all in one reading column.
//! Resource details, Instructions, Prompts and Contexts are laid out with it
//! (docs/internals/design-system.md, Document pages).

use crate::routes::resources::resource_presenters::RESOURCE_DETAIL_READER_MAX_WIDTH;
use desktop_ui::primitives::button::quiet_button;
use desktop_ui::primitives::heading::heading;
use desktop_ui::tokens::{PAGE_GUTTER, RESOURCE_PANEL_HEADER_HEIGHT};
use gpui::{App, Div, IntoElement, SharedString, Stateful, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, Icon, IconName, StyledExt as _, button::Button, h_flex};

/// The page's one column, which the title, the metadata, and the document all sit in, so they
/// share a left edge and a right edge. Compact, the pane is the window, so the column fills it;
/// otherwise it starts from the left and stops at a reading width.
pub(crate) fn reader_column(compact: bool) -> Div {
    div()
        .w_full()
        .when(!compact, |column| {
            column
                .max_w(px(RESOURCE_DETAIL_READER_MAX_WIDTH))
                .self_start()
        })
        .px(px(PAGE_GUTTER))
}

/// The wide page's title row: the title, then its actions. It is as tall as the list's toolbar
/// beside it, so the two titles share a line, and every view shown in the pane uses it, so the
/// title and the close button never move between them.
pub(crate) fn canvas_header(id: &'static str) -> Stateful<Div> {
    reader_column(false)
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_none()
        .h(px(RESOURCE_PANEL_HEADER_HEIGHT))
        .items_center()
        .justify_between()
        .gap_3()
}

/// The narrow page's header: `back` on a line of its own. The caller adds its
/// [`canvas_title_row`]. `prefix` names its parts.
pub(crate) fn compact_canvas_header(prefix: &'static str, back: impl IntoElement) -> Stateful<Div> {
    let navigation = format!("{prefix}-compact-navigation");
    reader_column(true)
        .id(SharedString::from(format!("{prefix}-compact-header")))
        .flex()
        .flex_col()
        .flex_none()
        .pt_2()
        .pb_1()
        .child(
            h_flex()
                .id(SharedString::from(navigation.clone()))
                .debug_selector(move || navigation)
                .w_full()
                .child(back),
        )
}

/// The narrow header's title and its actions.
pub(crate) fn canvas_title_row(id: &'static str) -> Stateful<Div> {
    h_flex()
        .id(id)
        .debug_selector(move || id.to_owned())
        .min_h(px(CANVAS_TITLE_ROW_HEIGHT))
        .items_center()
        .justify_between()
        .gap_3()
}

const CANVAS_TITLE_ROW_HEIGHT: f32 = 36.;

/// The document's title beside or under its list: a level 2 heading, since the document is a
/// section of its page.
pub(crate) fn canvas_title(
    id: &'static str,
    text: impl Into<SharedString>,
) -> gpui_base::ObservedElement<Stateful<Div>> {
    titled(id, text, 2)
}

/// The title of a document that is the whole page: its level 1 heading.
pub(crate) fn canvas_page_title(
    id: &'static str,
    text: impl Into<SharedString>,
) -> gpui_base::ObservedElement<Stateful<Div>> {
    titled(id, text, 1)
}

fn titled(
    id: &'static str,
    text: impl Into<SharedString>,
    level: usize,
) -> gpui_base::ObservedElement<Stateful<Div>> {
    heading(id, text, level)
        .debug_selector(move || id.to_owned())
        .flex_1()
        .w_full()
        .min_w(px(0.))
        .truncate()
        .font_semibold()
        .text_xl()
}

/// The quiet link above a compact title that goes back to `parent`: an arrow and its name.
pub(crate) fn back_link(id: &'static str, parent: impl Into<SharedString>, cx: &App) -> Button {
    let parent = parent.into();
    quiet_button(id, cx)
        .icon(IconName::ArrowLeft)
        .accessibility_label(format!("Back to {parent}"))
        .px(px(BACK_LINK_PADDING))
        .ml(px(-BACK_LINK_PADDING))
        .max_w_full()
        .child(div().min_w_0().truncate().child(parent))
}

const BACK_LINK_PADDING: f32 = 8.;

/// How far an icon button's glyph sits in from the button's edge. The last control moves out by
/// this much, so its glyph, not its empty box, ends at the gutter.
pub(crate) const CONTROL_GLYPH_INSET: f32 = 9.;

/// The hairline the document starts below.
pub(crate) fn canvas_divider(cx: &App) -> Div {
    div().flex_none().h(px(1.)).w_full().bg(cx.theme().border)
}

/// The line above a list row: faint, and only as wide as the words, while the row's hover
/// reaches the page's edges. The row is `relative`.
pub(crate) fn row_hairline(cx: &App) -> Div {
    div()
        .absolute()
        .top_0()
        .left(px(PAGE_GUTTER))
        .right(px(PAGE_GUTTER))
        .h_px()
        .bg(cx.theme().border.opacity(0.7))
}

/// An exception that wants the user's attention, on a calm warning tint: its words, then its
/// actions at the end, wrapping under the words when the pane is narrow.
pub(crate) fn warning_strip(row: Div, cx: &App) -> Div {
    row.w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_1p5()
        .rounded(cx.theme().radius)
        .bg(cx.theme().warning.opacity(WARNING_STRIP_TINT))
        .text_color(cx.theme().foreground)
}

const WARNING_STRIP_TINT: f32 = 0.1;

/// A warning strip's words after their mark, so the state never rests on color alone.
pub(crate) fn warning_words(words: impl IntoElement, cx: &App) -> impl IntoElement {
    h_flex()
        .min_w_0()
        .items_start()
        .gap_1p5()
        .child(
            Icon::new(IconName::TriangleAlert)
                .size_3()
                .flex_none()
                .mt(px(3.))
                .text_color(cx.theme().warning),
        )
        .child(div().min_w_0().child(words))
}
