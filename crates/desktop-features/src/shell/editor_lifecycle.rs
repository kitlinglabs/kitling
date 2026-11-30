use gpui::{
    AnyWindowHandle, App, Context, Entity, Global, PromptLevel, Subscription, Task, WeakEntity,
    Window,
};
use gpui_component::{WindowExt as _, notification::Notification};
use std::path::Path;

use crate::routes::resource_editor::drafts::clear_resource_draft;
use crate::routes::resources::resource_route::InlineEditStatus;
use crate::{
    actions::CloseWindow, shell::desktop_shell::KitlingDesktop,
    shell::desktop_shell::MutationState, shell::menu_bar::MenuBarHost,
};
use desktop_app::navigation::Route;

#[derive(Default)]
struct EditorWindows {
    windows: Vec<(AnyWindowHandle, WeakEntity<KitlingDesktop>)>,
    quitting: bool,
}

impl Global for EditorWindows {}

pub(crate) fn register_window(view: &Entity<KitlingDesktop>, window: &Window, cx: &mut App) {
    let weak = view.downgrade();
    let registry = cx.default_global::<EditorWindows>();
    registry
        .windows
        .retain(|(_, view)| view.upgrade().is_some());
    registry
        .windows
        .push((window.window_handle(), weak.clone()));
    window.on_window_should_close(cx, move |window, cx| {
        let _ = weak.update(cx, |this, cx| {
            this.request_close_window(&CloseWindow, window, cx);
        });
        false
    });
}

/// The window actions from outside a window go to, with its shell: the active Kitling window,
/// else the first one open.
fn front_shell(cx: &mut App) -> Option<(AnyWindowHandle, Entity<KitlingDesktop>)> {
    let active = cx.active_window();
    let registry = cx.default_global::<EditorWindows>();
    registry
        .windows
        .retain(|(_, view)| view.upgrade().is_some());
    let (window, shell) = active
        .and_then(|active| {
            registry
                .windows
                .iter()
                .find(|(window, _)| *window == active)
        })
        .or_else(|| registry.windows.first())?;
    Some((*window, shell.upgrade()?))
}

/// Dispatches `action` in the front window from its shell's root (`kitling-root`), where the
/// route handlers are. An app-level dispatch starts at whatever has focus, or at the window's
/// root when nothing in the shell does (a toast's button, a window just activated), and never
/// reaches them. The window must have drawn a frame; one that has not gets nothing. It runs
/// once the current update ends, since a toast's click arrives while its window is updating.
pub(crate) fn dispatch_to_shell(action: &dyn gpui::Action, cx: &mut App) {
    let Some((window, shell)) = front_shell(cx) else {
        cx.dispatch_action(action);
        return;
    };
    let action = action.boxed_clone();
    cx.defer(move |cx| {
        let dispatched = window.update(cx, |_, window, cx| {
            let focus = shell.read(cx).focus_handle.clone();
            focus.dispatch_action(action.as_ref(), window, cx);
        });
        if dispatched.is_err() {
            tracing::warn!("the Kitling window closed before it could show what was asked");
        }
    });
}

/// Shows a status `notification`, or holds it in the front window while Setup shows there, as
/// its other notices are; it shows once Setup ends.
pub(crate) fn announce_unless_setup(notification: gpui::SystemNotification, cx: &mut App) {
    if let Some((_, shell)) = front_shell(cx)
        && shell.read(cx).route(cx) == Route::Setup
    {
        shell.update(cx, |shell, _| {
            shell
                .held_notices
                .push(super::change_notices::HeldNotice::Status(notification));
        });
        return;
    }
    crate::shell::notifications::show(notification, cx);
}

pub(crate) fn request_quit(cx: &mut App) {
    let registry = cx.default_global::<EditorWindows>();
    if registry.quitting {
        return;
    }
    registry
        .windows
        .retain(|(_, view)| view.upgrade().is_some());
    registry.quitting = true;
    let windows = registry.windows.clone();
    cx.spawn(async move |cx| {
        for (window, view) in windows {
            let guard = window.update(cx, |_, window, cx| {
                view.update(cx, |this, cx| this.confirm_editor_transition(window, cx))
            });
            if let Ok(Ok(guard)) = guard
                && !guard.await
            {
                cx.update(|cx| cx.global_mut::<EditorWindows>().quitting = false);
                return;
            }
        }
        cx.update(|cx| {
            // The front window's frame is the one the next launch opens with.
            if let Some((window, _)) = front_shell(cx) {
                let _ = window.update(cx, |_, window, cx| {
                    crate::shell::app_window::remember_window_frame(window, cx);
                });
            }
            MenuBarHost::prepare_for_quit(cx);
            cx.quit();
        });
    })
    .detach();
}

impl KitlingDesktop {
    /// Whether any open edit is unsaved, and whether any save is in flight. A view or editor that
    /// was never built has neither.
    fn editor_lifecycle_state(&self, cx: &App) -> (bool, bool) {
        let (context_dirty, context_saving) = self
            .context_view
            .as_ref()
            .map(|view| view.read(cx).lifecycle_state())
            .unwrap_or_default();
        let (prompt_dirty, prompt_saving) =
            self.prompt_view.as_ref().map_or((false, false), |view| {
                let prompt = view.read(cx);
                (prompt.has_unsaved_changes(cx), prompt.lifecycle_saving())
            });
        let editor_dirty = self.resource_editor.as_ref().is_some_and(|editor| {
            let editor = editor.read(cx);
            editor.intent(cx).is_some() && editor.is_dirty(cx)
        });
        // A rename waiting on the person is unsaved, not saving: a transition never waits on it.
        let inspector = self.resource_route.read(cx).inline_edit_status();
        // Edits the inspector moved away from still count until their save or rename settles.
        let (left_dirty, left_saving) = self.resource_route.read(cx).left_edit_status();
        let dirty = context_dirty
            || prompt_dirty
            || editor_dirty
            || left_dirty
            || inspector.is_some_and(|status| status != InlineEditStatus::Clean);
        let saving = context_saving
            || prompt_saving
            || self.mutation_busy(cx)
            || left_saving
            || matches!(
                inspector,
                Some(InlineEditStatus::Saving | InlineEditStatus::SavingWithQueuedCommit)
            );
        (dirty, saving)
    }

    /// Signals whenever any state read by `editor_lifecycle_state` may have changed, so a
    /// transition can wait for in-flight saves to finish without polling.
    fn observe_editor_lifecycle(
        &self,
        cx: &mut Context<Self>,
    ) -> (Vec<Subscription>, async_channel::Receiver<()>) {
        let (sender, receiver) = async_channel::bounded(1);
        let wake = move || {
            let _ = sender.try_send(());
        };
        // Views and the editor that were never built hold nothing to wait on.
        let mut subscriptions = Vec::new();
        if let Some(view) = &self.context_view {
            subscriptions.push(cx.observe(view, {
                let wake = wake.clone();
                move |_, _, _| wake()
            }));
        }
        if let Some(view) = &self.prompt_view {
            subscriptions.push(cx.observe(view, {
                let wake = wake.clone();
                move |_, _, _| wake()
            }));
        }
        if let Some(editor) = &self.resource_editor {
            let editor_state = editor.read(cx).state().clone();
            subscriptions.push(cx.observe(&editor_state, {
                let wake = wake.clone();
                move |_, _, _| wake()
            }));
        }
        subscriptions.extend([
            cx.observe(&self.mutation_state, {
                let wake = wake.clone();
                move |_, _, _| wake()
            }),
            // The inspector's edit session lives on the Resources route.
            cx.observe(&self.resource_route, {
                let wake = wake.clone();
                move |_, _, _| wake()
            }),
            cx.observe_self(move |_, _| wake()),
        ]);
        (subscriptions, receiver)
    }

    pub(crate) fn confirm_editor_transition(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if self.lifecycle_pending {
            return Task::ready(false);
        }
        self.lifecycle_pending = true;
        self.resource_route
            .update(cx, |route, _| route.suspend_saves());
        let (dirty, _) = self.editor_lifecycle_state(cx);
        let prompt = dirty.then(|| prompt_transition(window, cx));
        let (lifecycle_observations, lifecycle_changed) = self.observe_editor_lifecycle(cx);
        cx.spawn_in(window, async move |view, cx| {
            // Keep the observations alive for as long as the transition waits on them.
            let _observations = lifecycle_observations;
            let choice = match prompt {
                Some(prompt) => prompt.await,
                None => TransitionChoice::Save,
            };
            if choice == TransitionChoice::Cancel {
                let _ = view.update(cx, Self::cancel_transition);
                return false;
            }
            if choice == TransitionChoice::Discard {
                let _ = view.update_in(cx, |this, _, cx| {
                    this.resource_route.update(cx, |route, _| route.cancel_draft_work());
                    if let Some(editor) = &this.resource_editor {
                        let editor_state = editor.read(cx).state().clone();
                        editor_state.update(cx, |state, cx| {
                            state.pause_autosave();
                            cx.notify();
                        });
                    }
                });
            }
            let mut save_started = false;
            loop {
                let Ok((dirty, saving)) = view.update_in(cx, |this, _, cx| this.editor_lifecycle_state(cx)) else {
                    return false;
                };
                if !saving && choice == TransitionChoice::Save && !save_started {
                    save_started = true;
                    let committed = view.update_in(cx, |this, window, cx| {
                    // During a review this saves the proposal, as Save all does.
                    if let Some(view) = &this.context_view {
                        view.update(cx, |view, cx| {
                            if view.has_unsaved_changes() {
                                view.save(window, cx);
                            }
                        });
                    }
                    if let Some(view) = &this.prompt_view {
                        view.update(cx, |view, cx| {
                            if view.has_unsaved_changes(cx) {
                                view.save(window, cx);
                            }
                        });
                    }
                    if let Some(editor) = &this.resource_editor {
                        let dirty = {
                            let editor = editor.read(cx);
                            editor.intent(cx).is_some() && editor.is_dirty(cx)
                        };
                        if dirty {
                            editor.update(cx, |editor, cx| editor.save_resource(window, cx));
                        }
                    }
                    // A rename of the inspector's edit asks first, as any other commit does.
                    this.resource_route
                        .update(cx, crate::routes::resources::resource_route::ResourceRoute::commit_resource_edit)
                });
                    if let Ok(committed) = committed
                        && !committed.await
                    {
                        let _ = view.update(cx, Self::cancel_transition);
                        return false;
                    }
                    continue;
                }
                if !saving {
                    let mut allowed = transition_allowed(choice == TransitionChoice::Discard, dirty);
                    if allowed && choice == TransitionChoice::Discard {
                        allowed = match view.update_in(cx, |this, _, cx| this.clear_transition_drafts(cx)) {
                            Ok(cleanup) => cleanup.await,
                            Err(_) => false,
                        };
                    }
                    let _ = view.update_in(cx, |this, window, cx| {
                        this.end_transition(allowed, cx);
                        if !allowed {
                            let message = if choice == TransitionChoice::Discard {
                                "Some drafts could not be discarded. Your edits are still open. Try again."
                            } else {
                                "Some changes could not be saved. Review your edits and try again."
                            };
                            window.push_notification(Notification::error(message), cx);
                        }
                    });
                    return allowed;
                }
                if lifecycle_changed.recv().await.is_err() {
                    return false;
                }
            }
        })
    }

    /// Ends a transition the person cancelled: the window stays open and its edits carry on.
    fn cancel_transition(&mut self, cx: &mut Context<Self>) {
        self.end_transition(false, cx);
    }

    /// Every transition ends here. One that did not go ahead leaves the window open with its
    /// edits, so the saves and autosave a Discard paused carry on.
    fn end_transition(&mut self, allowed: bool, cx: &mut Context<Self>) {
        self.lifecycle_pending = false;
        self.resource_route
            .update(cx, |route, cx| route.resume_saves(!allowed, cx));
        if !allowed && let Some(editor) = &self.resource_editor {
            let editor_state = editor.read(cx).state().clone();
            editor_state.update(cx, |state, cx| state.resume_autosave(cx));
        }
    }

    fn clear_transition_drafts(&self, cx: &Context<Self>) -> Task<bool> {
        let mut drafts = Vec::new();
        if let Some(identity) = self.resource_route.read(cx).draft_identity() {
            drafts.push(identity);
        }
        let editor = self
            .resource_editor
            .as_ref()
            .map(|editor| editor.read(cx).state().read(cx));
        if let Some(editor) = editor
            && let (
            Some(desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent::Update {
                resource_id,
                ..
            }),
            Some(draft_id),
        ) = (editor.intent(), editor.draft_id())
            && !drafts
                .iter()
                .any(|(id, draft)| id == resource_id && draft == draft_id)
        {
            drafts.push((resource_id.clone(), draft_id.clone()));
        }
        let Some(handle) = self.library.read(cx).request_handle() else {
            return Task::ready(drafts.is_empty());
        };
        let cleared = drafts
            .into_iter()
            .map(|(resource_id, draft_id)| {
                clear_resource_draft(Some(handle.clone()), resource_id, draft_id)
            })
            .collect::<Vec<_>>();
        cx.spawn(async move |_, _| {
            for cleared in cleared {
                let Some(cleared) = cleared else {
                    return false;
                };
                if cleared.await.is_err() {
                    return false;
                }
            }
            true
        })
    }

    /// Sets the Library that couldn't open aside and starts an empty one in its folder, once the
    /// person confirms. Nothing is deleted: the old folder is renamed beside it. The new Library
    /// opens on Setup, as a first launch does.
    pub(crate) fn start_new_library(
        &mut self,
        _: &crate::actions::StartNewLibrary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let library = self.library.read(cx);
        let Some(root) = library
            .library_open_failed()
            .then(|| library.data_root().map(Path::to_path_buf))
            .flatten()
        else {
            return;
        };
        // The app's clock, not the system's: the verify sandbox pins it, so the name it shows
        // reads the same on every day.
        let date = crate::features::relative_time::today(cx)
            .format("%Y-%m-%d")
            .to_string();
        let aside = runtime::library_folder::aside_path(&root, &date)
            .and_then(|aside| {
                aside
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "a new name".to_owned());
        let answer = window.prompt(
            PromptLevel::Info,
            "Start a new Library?",
            Some(&format!(
                "Kitling moves this one to “{aside}” beside it and starts an empty one. Nothing is deleted."
            )),
            &["Start a new Library", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            if !matches!(answer.await, Ok(0)) {
                return;
            }
            let moved = {
                let root = root.clone();
                cx.background_executor()
                    .spawn(async move { runtime::library_folder::set_aside(&root, &date) })
                    .await
            };
            let _ = view.update_in(cx, |this, window, cx| match moved {
                Ok(_) => {
                    this.switch_to_library(&root, window, cx);
                    this.show_setup(&crate::actions::ShowSetup, window, cx);
                }
                Err(error) => {
                    tracing::warn!(library = %root.display(), %error, "could not set the Library aside");
                    window.push_notification(
                        Notification::error("Couldn’t set your Library aside. Nothing was changed."),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Drops the old Library's state from every route and opens `path` on the Resources route:
    /// the empty Library Start a new Library made in the same folder, or another Library in tests.
    pub(crate) fn switch_to_library(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.library.update(cx, |library, cx| {
            library.switch_library(path.to_path_buf(), window, cx);
        });
        self.mutation_state
            .update(cx, MutationState::forget_outstanding);
        // Views and the editor that were never built have nothing of the old Library;
        // they read the new one when they are built.
        if let Some(editor) = &self.resource_editor {
            editor.update(cx, |editor, cx| editor.reset_for_library_switch(window, cx));
        }
        self.resource_route.update(cx, |route, cx| {
            route.reset_for_library_switch(cx);
            route.clear_detail(cx);
        });
        if let Some(view) = &self.context_view {
            view.update(cx, |view, cx| {
                view.set_data_root(Some(path.to_path_buf()), cx);
            });
        }
        if let Some(view) = &self.prompt_view {
            view.update(cx, |view, cx| {
                view.set_data_root(Some(path.to_path_buf()), cx);
            });
        }
        self.library_route.update(cx, |route, cx| {
            route.reset_for_library_switch();
            cx.notify();
        });
        self.resource_route
            .update(cx, |route, cx| route.select(None, cx));
        self.set_route(Route::Resources, window, cx);
        self.library
            .update(cx, |library, cx| library.open_library(window, cx));
    }

    pub(crate) fn request_close_window(
        &mut self,
        _: &CloseWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let guard = self.confirm_editor_transition(window, cx);
        cx.spawn_in(window, async move |_, cx| {
            if guard.await {
                let _ = cx.update(|window, cx| {
                    crate::shell::app_window::remember_window_frame(window, cx);
                    window.remove_window();
                });
            }
        })
        .detach();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TransitionChoice {
    Save,
    Cancel,
    Discard,
}

fn prompt_transition(window: &mut Window, cx: &mut App) -> Task<TransitionChoice> {
    let prompt = window.prompt(
        PromptLevel::Warning,
        "Save your changes?",
        Some("Your unsaved edits will be lost if you discard them."),
        &["Save", "Cancel", "Discard"],
        cx,
    );
    cx.spawn(async move |_| match prompt.await {
        Ok(0) => TransitionChoice::Save,
        Ok(2) => TransitionChoice::Discard,
        _ => TransitionChoice::Cancel,
    })
}

const fn transition_allowed(discard: bool, dirty: bool) -> bool {
    discard || !dirty
}

#[cfg(test)]
mod tests {
    use super::transition_allowed;

    #[test]
    fn unsaved_edits_keep_the_editor_open_unless_discarded() {
        assert!(!transition_allowed(false, true));
        assert!(transition_allowed(false, false));
        assert!(transition_allowed(true, true));
    }
}
