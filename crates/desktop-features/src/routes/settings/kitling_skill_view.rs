//! Settings › Agents, the "Kitling skill" row: a switch that adds Kitling's own skill
//! to the open Library, or deletes Kitling's copy (`runtime::kitling_skill`).
//!
//! The switch shows what the Library holds, read again whenever the Library's status changes,
//! so deleting the skill from the Library turns it off here too. While a change is being made
//! the switch shows the requested state and can't be pressed; a refused change (the user's own
//! skill already has the name) says why under the row.

use super::agents_settings::{KITLING_SKILL_DESCRIPTION, KITLING_SKILL_LABEL, kitling_skill_on};
use super::settings_view::settings_error;
use crate::features::settings_layout::settings_row;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use gpui::{
    Context, Entity, IntoElement, ParentElement as _, Render, SharedString, Subscription, Task,
    Window, prelude::*,
};
use gpui_component::{Disableable as _, switch::Switch, v_flex};
use runtime::kitling_skill::KitlingSkillState;

pub(crate) struct KitlingSkillView {
    library: Entity<LibrarySessionController>,
    state: Option<KitlingSkillState>,
    requested: Option<bool>,
    error: Option<SharedString>,
    read_task: Option<Task<()>>,
    change_task: Option<Task<()>>,
    _subscription: Subscription,
}

impl KitlingSkillView {
    pub(crate) fn new(library: Entity<LibrarySessionController>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&library, |this, _, event, cx| match event {
            LibrarySessionEvent::Attached(_) | LibrarySessionEvent::StatusUpdated => {
                this.read(cx);
            }
            LibrarySessionEvent::Detached => {
                this.state = None;
                this.requested = None;
                this.error = None;
                this.read_task = None;
                this.change_task = None;
                cx.notify();
            }
            LibrarySessionEvent::Query(_)
            | LibrarySessionEvent::ResourcePageAccepted
            | LibrarySessionEvent::ProjectAdded(_) => {}
        });
        let mut view = Self {
            library,
            state: None,
            requested: None,
            error: None,
            read_task: None,
            change_task: None,
            _subscription: subscription,
        };
        view.read(cx);
        view
    }

    fn read(&mut self, cx: &Context<Self>) {
        if self.requested.is_some() {
            return;
        }
        let Some(handle) = self.library.read(cx).request_handle(cx) else {
            return;
        };
        let read = handle.read_kitling_skill(cx);
        self.read_task = Some(cx.spawn(async move |this, cx| {
            let state = read.await;
            let _ = this.update(cx, |this, cx| {
                match state {
                    Ok(state) => this.state = Some(state),
                    Err(error) => tracing::warn!(%error, "could not read the Kitling skill"),
                }
                cx.notify();
            });
        }));
    }

    fn set(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(handle) = self.library.read(cx).request_handle(cx) else {
            return;
        };
        self.requested = Some(on);
        self.error = None;
        let change = handle.set_kitling_skill(on, cx);
        self.change_task = Some(cx.spawn(async move |this, cx| {
            let state = change.await;
            let _ = this.update(cx, |this, cx| {
                this.requested = None;
                match state {
                    Ok(state) => this.state = Some(state),
                    Err(error) => {
                        this.error = Some(error.to_string().into());
                        this.read(cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for KitlingSkillView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let checked = self
            .requested
            .or_else(|| self.state.map(kitling_skill_on))
            .unwrap_or(false);
        v_flex()
            .gap_2()
            .child(settings_row(
                "kitling-skill-group",
                KITLING_SKILL_LABEL,
                KITLING_SKILL_DESCRIPTION,
                Switch::new("kitling-skill")
                    .checked(checked)
                    .disabled(self.state.is_none() || self.requested.is_some())
                    .accessibility_label(KITLING_SKILL_LABEL)
                    .tooltip("Toggle the Kitling skill")
                    .on_click(cx.listener(|this, enabled: &bool, _, cx| this.set(*enabled, cx))),
            ))
            .children(
                self.error
                    .clone()
                    .map(|error| settings_error("kitling-skill-error", error)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::{settle, shell_window};

    #[gpui::test]
    fn an_error_does_not_follow_the_window_to_another_library(cx: &mut gpui::TestAppContext) {
        let (shell, cx) = shell_window(cx);
        let library = shell.read_with(cx, |shell, _| shell.library.clone());
        let view = cx.update(|_, cx| cx.new(|cx| KitlingSkillView::new(library.clone(), cx)));
        view.update(cx, |view, _| {
            view.error = Some("that name is in use".into());
        });
        library.update(cx, |_, cx| cx.emit(LibrarySessionEvent::Detached));
        settle(cx);
        assert_eq!(view.read_with(cx, |view, _| view.error.clone()), None);
    }
}
