//! Undo setup: gives the harness folders back as they were before Kitling. On Setup's Ready step
//! and in Settings → General, only while there is something to undo. The page places its quiet
//! [`SetupUndoView::button`]; the view itself is what the undo came to.

use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use desktop_app::preference_writer::{SetupPreferenceChange, change_setup};
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, quiet_button};
use desktop_ui::primitives::status::{Tone, status_line};
use engine::setup::SetupUndone;
use gpui::{
    App, Context, Entity, EventEmitter, Role, SharedString, Subscription, Task, Window, div,
    prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, button::Button, h_flex, v_flex,
};
use std::path::{Path, PathBuf};

pub(crate) const UNDO_SETUP: &str = "Undo setup";
pub(crate) const UNDO_SETUP_DETAIL: &str =
    "Removes the copies Kitling added and puts back the originals it saved.";
const CONFIRM: &str = "Undo setup?";
const CONFIRM_DETAIL: &str = "Kitling removes the copies it added, puts back the originals it \
                              saved and turns every harness off. Copies you edited stay. Your \
                              Library keeps every item.";
const KEPT: &str = "Copies you edited stay where they are:";
const FAILED: &str = "Couldn’t undo all of Setup. Nothing you edited was changed.";

/// Every harness is off now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SetupUndoneEvent;

#[derive(Default)]
enum Progress {
    #[default]
    Offered,
    Undoing,
    Undone {
        line: SharedString,
        kept: Vec<Kept>,
    },
    Failed,
}

/// An edited copy that stays, and the original it had replaced.
struct Kept {
    path: SharedString,
    original: Option<(SharedString, PathBuf)>,
}

pub(crate) struct SetupUndoView {
    library: Entity<LibrarySessionController>,
    available: bool,
    progress: Progress,
    read: Option<Task<()>>,
    undo: Option<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<SetupUndoneEvent> for SetupUndoView {}

impl SetupUndoView {
    pub(crate) fn new(library: Entity<LibrarySessionController>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&library, |this, _, event, cx| {
            if matches!(event, LibrarySessionEvent::StatusUpdated) {
                this.check(cx);
            }
        });
        let mut view = Self {
            library,
            available: false,
            progress: Progress::default(),
            read: None,
            undo: None,
            _subscription: subscription,
        };
        view.check(cx);
        view
    }

    /// Whether an undo ran and there is something to say about it.
    pub(crate) const fn has_result(&self) -> bool {
        matches!(self.progress, Progress::Undone { .. } | Progress::Failed)
    }

    /// Offers the undo while there is one to do; what it does is confirmed first.
    pub(crate) fn button(undo: &Entity<Self>, cx: &App) -> Option<Button> {
        let view = undo.read(cx);
        let undoing = matches!(view.progress, Progress::Undoing);
        let offered = view.available || undoing || matches!(view.progress, Progress::Failed);
        let undo = undo.clone();
        offered.then(|| {
            quiet_button("undo-setup", cx)
                .label(UNDO_SETUP)
                .tooltip(UNDO_SETUP_DETAIL)
                .loading(undoing)
                .disabled(undoing)
                .on_click(move |_, window, cx| undo.update(cx, |undo, cx| undo.ask(window, cx)))
        })
    }

    pub(crate) fn check(&mut self, cx: &mut Context<Self>) {
        let Some(library) = self.library.read(cx).library_id(cx) else {
            return;
        };
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let read = supervisor.handle().setup_undo_available(&library, cx);
        self.read = Some(cx.spawn(async move |this, cx| {
            let Ok(available) = read.await else { return };
            let _ = this.update(cx, |this, cx| {
                // Set up again since: the result of the last undo no longer holds.
                if available && matches!(this.progress, Progress::Undone { .. }) {
                    this.progress = Progress::Offered;
                }
                if this.available != available {
                    this.available = available;
                    cx.notify();
                }
            });
        }));
    }

    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            CONFIRM,
            Some(CONFIRM_DETAIL),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok(UNDO_SETUP),
            ],
            cx,
        );
        self.undo = Some(cx.spawn(async move |this, cx| {
            if !matches!(confirmation.await, Ok(1)) {
                return;
            }
            let Ok(Some((off, home))) = this.update(cx, |this, cx| {
                let home = cx
                    .try_global::<ApplicationSupervisor>()?
                    .handle()
                    .harness_home();
                this.progress = Progress::Undoing;
                cx.notify();
                // Off first, so nothing is delivered again while the folders are given back.
                let off = change_setup(
                    SetupPreferenceChange::Harnesses {
                        confirmed: true,
                        enabled_mask: 0,
                        offered_mask: 0,
                    },
                    cx,
                );
                Some((off, home))
            }) else {
                return;
            };
            let undone = match off.await {
                Ok(()) => {
                    let Ok(Some(undone)) = this.update(cx, |this, cx| {
                        let library = this.library.read(cx).library_id(cx)?;
                        let handle = cx.try_global::<ApplicationSupervisor>()?.handle();
                        Some(handle.undo_setup(&library, cx))
                    }) else {
                        return;
                    };
                    undone.await.map_err(|error| error.to_string())
                }
                Err(error) => Err(error.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.progress = match undone {
                    Ok(undone) => {
                        this.available = false;
                        cx.emit(SetupUndoneEvent);
                        Progress::Undone {
                            line: undone_line(&undone).into(),
                            kept: undone
                                .kept
                                .into_iter()
                                .map(|kept| Kept {
                                    path: from_home(&kept.path, home.as_deref()).into(),
                                    original: kept.original.map(|original| {
                                        (
                                            from_home(&original, home.as_deref()).into(),
                                            original.into(),
                                        )
                                    }),
                                })
                                .collect(),
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "couldn't undo Setup");
                        Progress::Failed
                    }
                };
                cx.notify();
            });
        }));
    }

    fn kept_copies(kept: &[Kept], cx: &App) -> impl IntoElement {
        v_flex()
            .id("setup-undo-kept")
            .test_support()
            .role(Role::List)
            .aria_label(KEPT)
            .w_full()
            .gap_2()
            .text_sm()
            .child(KEPT)
            .children(kept.iter().enumerate().map(|(index, kept)| {
                let place = kept
                    .original
                    .as_ref()
                    .map(|(place, _)| format!("Your original is in {place}"));
                h_flex()
                    .id(("setup-undo-kept-copy", index))
                    .test_support()
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(place.as_ref().map_or_else(
                        || kept.path.to_string(),
                        |place| format!("{}. {place}", kept.path),
                    )))
                    .w_full()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(kept.path.clone())
                            .children(place.map(|place| {
                                div().text_color(cx.theme().muted_foreground).child(place)
                            })),
                    )
                    .children(kept.original.as_ref().map(|(_, original)| {
                        let original = original.clone();
                        app_button(("setup-undo-show-original", index), ButtonRole::Neutral)
                            .label("Show original")
                            .on_click(move |_, _, cx| cx.reveal_path(&original))
                    }))
            }))
    }
}

impl Render for SetupUndoView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let result = match &self.progress {
            Progress::Offered | Progress::Undoing => None,
            Progress::Failed => Some(status_line(
                "setup-undo-failed",
                SharedString::from(FAILED),
                Tone::Error,
                IconName::TriangleAlert,
                cx,
            )),
            Progress::Undone { line, .. } => Some(status_line(
                "setup-undone",
                line.clone(),
                Tone::Neutral,
                IconName::CircleCheck,
                cx,
            )),
        };
        let kept = match &self.progress {
            Progress::Undone { kept, .. } if !kept.is_empty() => Some(Self::kept_copies(kept, cx)),
            _ => None,
        };
        v_flex().w_full().gap_3().children(result).children(kept)
    }
}

/// Only what this undo did: a Library from an earlier Kitling has no saved original to put back.
fn undone_line(undone: &SetupUndone) -> String {
    let count = |count: usize, one: &str, many: &str| match count {
        0 => None,
        1 => Some(format!("1 {one}")),
        count => Some(format!("{count} {many}")),
    };
    let removed = count(undone.removed, "copy", "copies").map(|it| format!("removed {it}"));
    let restored =
        count(undone.restored, "original", "originals").map(|it| format!("put back {it}"));
    let did = [removed, restored]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" and ");
    if did.is_empty() {
        "Setup is undone. Your Library keeps every item.".to_owned()
    } else {
        format!("Setup is undone. Kitling {did}. Your Library keeps every item.")
    }
}

/// `path` as a person writes it: from `~` when it is under `home`.
pub(crate) fn from_home(path: &str, home: Option<&Path>) -> String {
    home.and_then(|home| Path::new(path).strip_prefix(home).ok())
        .map_or_else(
            || path.to_owned(),
            |rest| format!("~/{}", rest.to_string_lossy()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_undoing_did_is_all_it_says() {
        let line = |removed, restored| {
            undone_line(&SetupUndone {
                removed,
                restored,
                kept: Vec::new(),
            })
        };
        assert_eq!(
            line(3, 1),
            "Setup is undone. Kitling removed 3 copies and put back 1 original. Your Library \
             keeps every item."
        );
        // A Library from an earlier Kitling, whose originals went to the Trash.
        assert_eq!(
            line(2, 0),
            "Setup is undone. Kitling removed 2 copies. Your Library keeps every item."
        );
        assert_eq!(
            line(0, 0),
            "Setup is undone. Your Library keeps every item."
        );
    }
}
