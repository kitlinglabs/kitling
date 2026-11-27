//! The one-time review of copies an older Kitling made by mistake: byte-equal `impact-2`,
//! `impact-3` folders beside a Skill's own `impact` folder (docs/native-release-test-plan.md,
//! D4). Read once per Library after it opens, never over Setup; the sheet offers Remove N extra
//! copies or Keep, and either answer is recorded so it never shows again.

use super::change_notices::HeldNotice;
use super::desktop_shell::KitlingDesktop;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, open_sheet_dialog,
};
use crate::routes::library::sheet_dialogs::Sheet;
use desktop_app::navigation::Route;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::muted_line;
use engine::read_models::NumberedCopy;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, Role, SharedString, WeakEntity, Window,
    prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    Disableable as _, WindowExt as _, h_flex, notification::Notification, v_flex,
};

pub(crate) const NUMBERED_COPIES_TITLE: &str = "Copies Kitling made by mistake";
const KEEP: &str = "Keep";

/// What the sheet says above the list: about one skill or several, however many copies each.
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

/// The remove button: "Remove 1 extra copy" / "Remove 3 extra copies".
pub(crate) fn remove_label(count: usize) -> String {
    if count == 1 {
        "Remove 1 extra copy".to_owned()
    } else {
        format!("Remove {count} extra copies")
    }
}

/// What a finished removal says.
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
        let Some(library) = self.library.read(cx).library_id() else {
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

    /// Shows the review sheet, or holds it while Setup shows.
    pub(crate) fn offer_numbered_copies(
        &mut self,
        copies: Vec<NumberedCopy>,
        window: &mut Window,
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
                removing: false,
                shell,
                library: controller,
            });
            let focus = body.read(cx).focus_handle(cx);
            // Escape closes without deciding: the review shows again next launch.
            open_sheet_dialog(
                library.sheet_dialogs(),
                Sheet::NumberedCopies,
                window,
                cx,
                body,
                footer.into(),
                |_| NUMBERED_COPIES_TITLE.into(),
                |_, _| false,
                |_, _| true,
            );
            focus.focus(window, cx);
        });
    }
}

/// The sheet's body: why, then each copy as "impact — ~/.codex/skills/impact-2".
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
            .track_focus(&self.focus)
            .gap(px(16.))
            .child(muted_line("numbered-copies-line", line, cx))
            .child(
                v_flex()
                    .id("numbered-copies-list")
                    .test_support()
                    .role(Role::List)
                    .aria_label("Extra copies")
                    .gap_2()
                    .children(self.copies.iter().enumerate().map(|(index, copy)| {
                        let label = SharedString::from(format!("{} — {}", copy.name, copy.path));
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

/// Keep and Remove N extra copies.
pub(crate) struct NumberedCopiesFooter {
    count: usize,
    removing: bool,
    shell: WeakEntity<KitlingDesktop>,
    library: WeakEntity<LibrarySessionController>,
}

impl NumberedCopiesFooter {
    /// Records the answer, closing the sheet once it is written.
    fn resolve(footer: &Entity<Self>, remove: bool, window: &Window, cx: &mut App) {
        let (shell, library) = footer.update(cx, |footer, cx| {
            footer.removing = remove;
            cx.notify();
            (footer.shell.clone(), footer.library.clone())
        });
        let Some(library_id) = shell
            .upgrade()
            .and_then(|shell| shell.read(cx).numbered_copies_read.clone())
        else {
            return;
        };
        let task = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .resolve_numbered_copies(&library_id, remove, cx);
        window
            .spawn(cx, async move |cx| {
                let result = task.await;
                let _ = cx.update(|window, cx| {
                    let _ = library.update(cx, |library, cx| {
                        library.close_sheet(Sheet::NumberedCopies, window, cx);
                    });
                    match result {
                        Ok(removed) if remove => window
                            .push_notification(Notification::success(removed_message(removed)), cx),
                        Ok(_) => {}
                        Err(error) => {
                            tracing::warn!(%error, "could not resolve copies made by mistake");
                            window.push_notification(
                                Notification::error(
                                    "Kitling couldn't record your answer. It asks again next \
                                     launch.",
                                ),
                                cx,
                            );
                        }
                    }
                });
            })
            .detach();
    }
}

impl Render for NumberedCopiesFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let keep = cx.entity();
        let remove = cx.entity();
        let label = if self.removing {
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
                    .disabled(self.removing)
                    .on_click(move |_, window, cx| {
                        Self::resolve(&keep, false, window, cx);
                    }),
            )
            .child(
                app_button("numbered-copies-remove", ButtonRole::Primary)
                    .label(label)
                    .disabled(self.removing)
                    .on_click(move |_, window, cx| {
                        Self::resolve(&remove, true, window, cx);
                    }),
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
}
