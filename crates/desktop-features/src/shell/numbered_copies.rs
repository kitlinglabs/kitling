//! The one-time review of copies an older Kitling made by mistake: byte-equal `impact-2`,
//! `impact-3` folders beside a Skill's own `impact` folder.
//! Read once per Library after it opens, never over Setup; the sheet offers Remove N extra
//! copies or Keep, and either answer is recorded so it never shows again.

use super::change_notices::HeldNotice;
use super::desktop_shell::KitlingDesktop;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::shell::native_sheet::detach_in_host;
use crate::shell::sheet_dialogs::Sheet;
use crate::shell::sheet_dialogs::open_sheet_dialog;
use desktop_app::navigation::Route;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::muted_line;
use engine::read_models::NumberedCopy;
use gpui::{
    App, Context, FocusHandle, Focusable, Role, SharedString, WeakEntity, Window, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    Disableable as _, WindowExt as _, h_flex, notification::Notification, v_flex,
};

pub(crate) const NUMBERED_COPIES_TITLE: &str = "Copies Kitling made by mistake";
const KEEP: &str = "Keep";

pub(crate) fn numbered_copies_line(copies: &[NumberedCopy]) -> String {
    let one_skill = copies
        .iter()
        .all(|copy| copy.resource_id == copies[0].resource_id);
    match (one_skill, copies.len()) {
        (true, 1) => "An earlier Kitling copied this skill into a numbered folder. It holds the \
                      same files as the skill's own folder, so your harness sees the skill twice."
            .to_owned(),
        (true, _) => "An earlier Kitling copied this skill into numbered folders. Each holds the \
                      same files as the skill's own folder, so your harness sees the skill \
                      more than once."
            .to_owned(),
        (false, _) => "An earlier Kitling copied these skills into numbered folders. Each holds \
                       the same files as the skill's own folder, so your harness sees the skill \
                       more than once."
            .to_owned(),
    }
}

pub(crate) fn remove_label(count: usize) -> String {
    if count == 1 {
        "Remove 1 extra copy".to_owned()
    } else {
        format!("Remove {count} extra copies")
    }
}

fn removed_message(count: usize) -> String {
    match count {
        0 => "No extra copies were removed: they changed since Kitling looked.".to_owned(),
        1 => "Removed 1 extra copy.".to_owned(),
        count => format!("Removed {count} extra copies."),
    }
}

impl KitlingDesktop {
    /// Reads the open Library's copies made by mistake, once per Library and never while Setup
    /// shows (a fresh Library is still adopting there).
    pub(crate) fn read_numbered_copies(&mut self, window: &Window, cx: &Context<Self>) {
        if self.route(cx) == Route::Setup {
            return;
        }
        let Some(library) = self.library.read(cx).library_id(cx) else {
            return;
        };
        if self.numbered_copies_read.as_ref() == Some(&library) {
            return;
        }
        self.numbered_copies_read = Some(library.clone());
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .read_numbered_copies(&library, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(copies) if copies.is_empty() => {}
                Ok(copies) => this.offer_numbered_copies(copies, window, cx),
                Err(error) => tracing::warn!(%error, "could not read copies made by mistake"),
            });
        })
        .detach();
    }

    pub(crate) fn offer_numbered_copies(
        &mut self,
        copies: Vec<NumberedCopy>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx) == Route::Setup {
            self.held_notices.push(HeldNotice::NumberedCopies(copies));
            return;
        }
        let shell = cx.weak_entity();
        self.library.update(cx, |library, cx| {
            let body = cx.new(|cx| NumberedCopiesView::new(copies.clone(), cx));
            let controller = cx.weak_entity();
            let footer = cx.new(|_| NumberedCopiesFooter {
                count: copies.len(),
                resolving: None,
                shell,
                library: controller,
            });
            let focus = body.read(cx).focus_handle(cx);
            // Escape closes without deciding: the review shows again next launch.
            let _ = open_sheet_dialog(
                library.sheet_dialogs(),
                Sheet::NumberedCopies,
                |_| NUMBERED_COPIES_TITLE.into(),
                window,
                cx,
                move |spec, _, _| {
                    let spec = spec
                        .body_view(body)
                        .footer_view(footer)
                        .initial_focus(move |_, _| Some(focus.clone()))
                        .on_ok(|_, _| false);
                    (spec, ())
                },
            );
        });
    }
}

pub(crate) struct NumberedCopiesView {
    copies: Vec<NumberedCopy>,
    focus: FocusHandle,
}

impl NumberedCopiesView {
    fn new(copies: Vec<NumberedCopy>, cx: &Context<Self>) -> Self {
        Self {
            copies,
            focus: cx.focus_handle(),
        }
    }
}

impl Focusable for NumberedCopiesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for NumberedCopiesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let line = SharedString::from(numbered_copies_line(&self.copies));
        v_flex()
            .id("numbered-copies")
            .role(Role::Group)
            .aria_label("Extra copies")
            .track_focus(&self.focus)
            .gap(px(16.))
            .child(muted_line("numbered-copies-line", line, cx))
            .child(
                v_flex()
                    .id("numbered-copies-list")
                    .test_support()
                    // Named once, by the group around it.
                    .role(Role::List)
                    .gap_2()
                    .children(self.copies.iter().enumerate().map(|(index, copy)| {
                        let label = SharedString::from(format!("{} ({})", copy.name, copy.path));
                        gpui::div()
                            .id(("numbered-copy", index))
                            .test_support()
                            .role(Role::ListItem)
                            .aria_label(label.clone())
                            .text_sm()
                            .child(label)
                    })),
            )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Resolution {
    Keep,
    Remove,
}

pub(crate) struct NumberedCopiesFooter {
    count: usize,
    resolving: Option<Resolution>,
    shell: WeakEntity<KitlingDesktop>,
    library: WeakEntity<LibrarySessionController>,
}

impl NumberedCopiesFooter {
    fn resolve(&mut self, resolution: Resolution, window: &Window, cx: &mut Context<Self>) {
        if self.resolving.is_some() {
            return;
        }
        self.resolving = Some(resolution);
        cx.notify();
        let Some(library_id) = self
            .shell
            .upgrade()
            .and_then(|shell| shell.read(cx).numbered_copies_read.clone())
        else {
            return;
        };
        let remove = resolution == Resolution::Remove;
        let library = self.library.clone();
        let task = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .resolve_numbered_copies(&library_id, remove, cx);
        // The answer is said in the window under the sheet, which closes with it.
        detach_in_host(window, cx, async move |_, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                let _ = library.update(cx, |library, cx| {
                    library.close_sheet(Sheet::NumberedCopies, cx);
                });
                match result {
                    Ok(removed) if remove => window
                        .push_notification(Notification::success(removed_message(removed)), cx),
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(%error, "could not resolve copies made by mistake");
                        window.push_notification(
                            Notification::error(
                                "Kitling couldn't record your answer. It asks again next launch.",
                            ),
                            cx,
                        );
                    }
                }
            });
        });
    }
}

impl Render for NumberedCopiesFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.resolving.is_some();
        let label = if self.resolving == Some(Resolution::Remove) {
            "Removing…".to_owned()
        } else {
            remove_label(self.count)
        };
        h_flex()
            .justify_end()
            .gap(px(8.))
            .child(
                app_button("numbered-copies-keep", ButtonRole::Neutral)
                    .label(KEEP)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.resolve(Resolution::Keep, window, cx);
                    })),
            )
            .child(
                app_button("numbered-copies-remove", ButtonRole::Primary)
                    .label(label)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.resolve(Resolution::Remove, window, cx);
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_remove_button_counts_the_copies() {
        assert_eq!(remove_label(1), "Remove 1 extra copy");
        assert_eq!(remove_label(3), "Remove 3 extra copies");
    }

    #[gpui::test]
    fn the_result_is_said_in_the_window_the_sheet_closes_over(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::{
            TempLibrary, click, notice_count, open_library, settle_library, topmost_sheet,
        };
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let resource_id = library
            .create_skill("Impact", "# Impact")
            .unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            let copies = vec![NumberedCopy {
                resource_id,
                name: "Impact".to_owned(),
                path: "~/.claude/skills/impact-2".to_owned(),
            }];
            view.offer_numbered_copies(copies, window, cx);
        });
        settle_library(cx);
        let before = notice_count(cx);

        click("numbered-copies-remove", cx);
        settle_library(cx);
        assert!(topmost_sheet(cx).is_none());
        assert_eq!(notice_count(cx), before + 1);
    }
}
