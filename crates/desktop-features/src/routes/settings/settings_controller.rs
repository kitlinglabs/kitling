//! Clearing usage history from the Settings view: the confirmation and the Library mutation.

use super::SettingsView;
use crate::presenters::user_operation_error;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::shell::desktop_shell::MutationState;
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{Context, PromptButton, PromptLevel, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE_HISTORY_CLEAR_CONFIRMATION: &str =
    "Library sorting and usage summaries start fresh. No skills or harness files are removed.";

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(i64::MAX)
}

impl SettingsView {
    pub(super) fn request_clear_activity_history(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mutation_busy(cx) {
            return;
        }
        let prompt = window.prompt(
            PromptLevel::Critical,
            "Clear usage history?",
            Some(USAGE_HISTORY_CLEAR_CONFIRMATION),
            &[
                PromptButton::cancel("Cancel"),
                PromptButton::ok("Clear history"),
            ],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            if matches!(prompt.await, Ok(1)) {
                let _ = view.update_in(cx, |this, window, cx| {
                    this.clear_activity_history(window, cx);
                });
            }
        })
        .detach();
    }

    fn clear_activity_history(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutation_busy(cx) {
            return;
        }
        if self.library.read(cx).session().subscription().is_none() {
            window.push_notification(
                Notification::error("Your Library is still loading. Try again in a moment."),
                cx,
            );
            return;
        }
        let operation = self.library.read(cx).session().submit_mutation(
            LibraryMutation::ClearActivityHistory {
                effective_at_ms: current_epoch_ms(),
            },
        );
        let Ok(operation) = operation else {
            window.push_notification(
                Notification::error("Your Library is busy. Try again in a moment."),
                cx,
            );
            return;
        };
        let (admission, receiver) = operation.into_parts();
        let ticket = self.mutation_state.update(cx, MutationState::begin);
        cx.spawn_in(window, async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled"));
            let _ = view.update_in(cx, |this, window, cx| {
                this.mutation_state
                    .update(cx, |state, cx| state.finish(ticket, cx));
                if !this.library.read(cx).session().same_library(admission) {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome: MutationOutcome::ActivityHistoryCleared { .. },
                        ..
                    }) => {
                        this.library_route.update(cx, |route, cx| {
                            route.accept_status(read_model);
                            cx.notify();
                        });
                        this.library
                            .update(cx, LibrarySessionController::request_library_resource_page);
                        this.resource_route.update(cx, |route, cx| {
                            route.clear_detail(cx);
                            if route.active_route().is_library() {
                                route.request_detail(window, cx);
                            }
                        });
                        // Detached, nothing can be asked yet, and "still loading, try again" is
                        // wrong for a clear that worked. The next activity scan catches up.
                        this.library.update(cx, |library, cx| {
                            if library.session().subscription().is_some() {
                                library.refresh_usage_summaries(window, cx);
                            }
                        });
                        window
                            .push_notification(Notification::success("Usage history cleared."), cx);
                    }
                    Ok(LibraryMutationUpdate::Completed { .. }) => {
                        window.push_notification(
                            Notification::error(
                                "The Library returned an unexpected activity result. Try again.",
                            ),
                            cx,
                        );
                    }
                    Ok(LibraryMutationUpdate::Error(error)) | Err(error) => {
                        let message = user_operation_error("clear usage history", &error);
                        window.push_notification(Notification::error(message), cx);
                    }
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::USAGE_HISTORY_CLEAR_CONFIRMATION;
    use crate::test_harness::{TempLibrary, open_library, settle_library};

    #[test]
    fn clearing_activity_explicitly_preserves_resource_and_harness_files() {
        assert!(
            USAGE_HISTORY_CLEAR_CONFIRMATION.contains("No skills or harness files are removed")
        );
    }

    /// Reopening the Library moves the epoch while the mutation is in flight. The work still ends,
    /// and a shell left busy can never close or quit.
    #[gpui::test]
    fn a_mutation_that_outlives_its_library_epoch_still_ends(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.settings_view(window, cx).update(cx, |settings, cx| {
                settings.clear_activity_history(window, cx);
            });
            assert!(
                view.mutation_state.read(cx).is_busy(),
                "the mutation was not submitted"
            );
            view.library
                .update(cx, |library, cx| library.open_library(window, cx));
        });
        settle_library(cx);
        view.read_with(cx, |view, cx| {
            assert!(
                !view.mutation_state.read(cx).is_busy(),
                "the shell stayed busy after the mutation answered"
            );
        });
    }

    /// How many notices the window shows.
    fn notice_count(cx: &mut gpui::VisualTestContext) -> usize {
        cx.update(|window, cx| {
            gpui_component::Root::read(window, cx)
                .notification
                .read(cx)
                .notifications()
                .len()
        })
    }

    fn clear_activity(
        view: &mut crate::shell::desktop_shell::KitlingDesktop,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<crate::shell::desktop_shell::KitlingDesktop>,
    ) {
        view.settings_view(window, cx).update(cx, |settings, cx| {
            settings.clear_activity_history(window, cx);
        });
    }

    /// Calibrates the tests below: the answer says the history is cleared and that summaries are
    /// refreshing.
    #[gpui::test]
    fn clearing_activity_with_no_reopen_gives_both_notices(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, clear_activity);
        settle_library(cx);
        assert_eq!(notice_count(cx), 2);
    }

    /// The history was cleared, so the person hears so across a re-open.
    #[gpui::test]
    fn clearing_activity_answered_after_a_reopen_says_so(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        // Notices cannot be read back, so the count stands for them: "cleared", and "refreshing"
        // only if the answer found the window attached. "Still loading" would be one too many.
        let attached_at_answer = std::rc::Rc::new(std::cell::Cell::new(None));
        let seen = std::rc::Rc::clone(&attached_at_answer);
        let _subscription = cx.update(|_, cx| {
            let library = view.read(cx).library.clone();
            let mutation_state = view.read(cx).mutation_state.clone();
            cx.observe(&mutation_state, move |state, cx| {
                if !state.read(cx).is_busy() && seen.get().is_none() {
                    seen.set(Some(library.read(cx).session().subscription().is_some()));
                }
            })
        });
        view.update_in(cx, |view, window, cx| {
            clear_activity(view, window, cx);
            view.library
                .update(cx, |library, cx| library.open_library(window, cx));
        });
        settle_library(cx);
        let attached = attached_at_answer
            .get()
            .unwrap_or_else(|| panic!("the clear never answered"));
        assert_eq!(
            notice_count(cx),
            if attached { 2 } else { 1 },
            "the clear answered with the window {}",
            if attached { "attached" } else { "detached" }
        );
    }

    /// While the window is detached nothing can be asked for a refresh, and the answer must not
    /// add "still loading, try again" to a clear that worked.
    #[gpui::test]
    fn clearing_activity_answered_while_detached_gives_only_its_own_notice(
        cx: &mut gpui::TestAppContext,
    ) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            clear_activity(view, window, cx);
            view.library
                .update(cx, |library, _| library.session_mut().detach_window());
        });
        settle_library(cx);
        assert_eq!(notice_count(cx), 1);
    }

    /// A clear of the old Library answers after a switch: nothing of it shows in the new one.
    #[gpui::test]
    fn clearing_activity_answered_after_a_switch_does_not_reach_the_new_library(
        cx: &mut gpui::TestAppContext,
    ) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            clear_activity(view, window, cx);
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);
        assert_eq!(notice_count(cx), 0, "the new Library shows the old notice");
    }
}
