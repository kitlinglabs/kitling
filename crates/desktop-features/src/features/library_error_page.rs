//! The page Setup and Resources show in place of their content when the Library could not be
//! opened and no status has loaded.

use crate::actions::{ChooseLibrary, RefreshStatus};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use gpui::{App, FocusHandle, IntoElement, RenderOnce, Role, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, IconName, StyledExt as _};

/// "Try again" dispatches `RefreshStatus`, which opens the Library again after a failed open, and
/// "Choose another library" dispatches `ChooseLibrary`. Both go to `shell_focus`, the shell root's
/// focus handle, so they reach the shell whatever holds focus.
///
/// There is no "no Library yet" state: startup always opens the chosen or the default Library.
#[derive(IntoElement)]
pub(crate) struct LibraryErrorPage {
    shell_focus: FocusHandle,
}

impl LibraryErrorPage {
    pub(crate) const fn new(shell_focus: FocusHandle) -> Self {
        Self { shell_focus }
    }
}

impl RenderOnce for LibraryErrorPage {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { shell_focus } = self;
        let title = "Library couldn't be opened";
        let description = "Check that the Library folder is available, then try again.";
        let retry_focus = shell_focus.clone();
        div()
            .id("library-error")
            .role(Role::Main)
            .aria_label(title)
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .p_8()
            .gap_3()
            .child(
                div()
                    .id("library-error-heading")
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label(title)
                    .text_xl()
                    .font_semibold()
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(560.))
                    .text_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(description),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        app_button("retry-library-open", ButtonRole::Primary)
                            .label("Try again")
                            .icon(IconName::Redo2)
                            .on_click(move |_, window, cx| {
                                retry_focus.dispatch_action(&RefreshStatus, window, cx);
                            }),
                    )
                    .child(
                        app_button("choose-library", ButtonRole::Neutral)
                            .label("Choose another library")
                            .icon(IconName::FolderOpen)
                            .on_click(move |_, window, cx| {
                                shell_focus.dispatch_action(&ChooseLibrary, window, cx);
                            }),
                    ),
            )
    }
}
