//! The Trust project sheet's body (design spec S1). It observes [`ProjectTrustSheet`] and
//! renders one heading's worth of content: a line, the counts, Show details, and the footer.
//!
//! Copying is a trust grant, so it activates by click, Space on the focused button, or
//! ⌘Return (named in the Copy button's tooltip). A bare Return reaches the dialog's confirm handler, which does nothing; Escape
//! cancels.

use super::add_from_git_view::on_controller;
use super::library_session_controller::LibrarySessionController;
use super::project_trust::{ProjectTrustPhase, ProjectTrustSheet, can_trust};
use super::project_trust_presenters::{
    TRUST_PROJECT_BUSY, TRUST_PROJECT_CONFIRM, TRUST_PROJECT_CONFIRM_TOOLTIP, TRUST_PROJECT_FAILED,
    TRUST_PROJECT_FILES_CHANGED, TRUST_PROJECT_HONESTY, TRUST_PROJECT_NOT_NOW,
    TRUST_PROJECT_NOT_NOW_TOOLTIP, TRUST_PROJECT_RETRY, TRUST_PROJECT_UNREADABLE_TOOLTIP,
    trust_project_counts, trust_project_details_label, trust_project_lead, trust_project_loading,
    trust_project_permission_lines, trust_project_read_error, trust_project_script_lines,
    trust_project_unreadable,
};
use crate::actions::ConfirmProjectTrust;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, disclosure_button};
use desktop_ui::primitives::sheet_footer::sheet_footer;
use desktop_ui::primitives::status::muted_line;
use engine::project_trust::ProjectTrustSummary;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Render, Role,
    Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, collapsible::Collapsible, h_flex, spinner::Spinner, v_flex,
};

pub(crate) const PROJECT_TRUST_CONTEXT: &str = "ProjectTrustSheet";
pub(crate) const PROJECT_TRUST_SHEET_WIDTH: f32 = 480.;

pub(crate) struct ProjectTrustSheetView {
    sheet: Entity<ProjectTrustSheet>,
    controller: WeakEntity<LibrarySessionController>,
    focus: FocusHandle,
    _observe: Subscription,
}

impl ProjectTrustSheetView {
    pub(crate) fn new(
        sheet: Entity<ProjectTrustSheet>,
        controller: WeakEntity<LibrarySessionController>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // A disabled button (Trust while busy, the old Try again) drops focus. Bring it back to
        // the sheet so Escape and ⌘Return keep working.
        let observe = cx.observe_in(&sheet, window, |this, _, window, cx| {
            if !this.focus.contains_focused(window, cx) {
                this.focus.focus(window, cx);
            }
            cx.notify();
        });
        Self {
            sheet,
            controller,
            focus: cx.focus_handle(),
            _observe: observe,
        }
    }

    /// Show details, only when there is something to show: the scripts and permissions the
    /// counts flag. A Project of plain files has no details.
    fn details(&self, summary: &ProjectTrustSummary, cx: &Context<Self>) -> Option<AnyElement> {
        let scripts = trust_project_script_lines(summary);
        let permissions = trust_project_permission_lines(summary);
        if scripts.is_empty() && permissions.is_empty() && summary.capability_fields == 0 {
            return None;
        }
        let open = self.sheet.read(cx).details_open();
        let sheet = self.sheet.clone();
        let details = Collapsible::new()
            .open(open)
            .gap(px(8.))
            .child(
                disclosure_button(
                    "project-trust-details",
                    trust_project_details_label(open),
                    open,
                    cx,
                )
                .on_click(move |_, _, cx| {
                    sheet.update(cx, ProjectTrustSheet::toggle_details);
                }),
            )
            .content(
                v_flex()
                    .id("project-trust-details-content")
                    .gap(px(4.))
                    .children(scripts.into_iter().map(|script| {
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .child(script)
                    }))
                    .children(permissions.into_iter().map(|permission| {
                        div()
                            .text_xs()
                            .text_color(cx.theme().foreground)
                            .child(permission)
                    }))
                    .child(muted_line(
                        "project-trust-honesty",
                        TRUST_PROJECT_HONESTY,
                        cx,
                    )),
            )
            .into_any_element();
        Some(details)
    }

    fn summary_content(
        &self,
        summary: &ProjectTrustSummary,
        failed: bool,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut lines = vec![
            div().child(trust_project_lead(summary)).into_any_element(),
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(trust_project_counts(summary))
                .into_any_element(),
        ];
        if let Some(unreadable) = trust_project_unreadable(summary) {
            lines.push(
                h_flex()
                    .gap(px(8.))
                    .child(muted_line("project-trust-unreadable", unreadable, cx))
                    .child(
                        app_button("project-trust-unreadable-retry", ButtonRole::Neutral)
                            .label(TRUST_PROJECT_RETRY)
                            .on_click(on_controller(
                                &self.controller,
                                LibrarySessionController::retry_project_trust,
                            )),
                    )
                    .into_any_element(),
            );
        }
        if self.sheet.read(cx).files_changed() {
            lines.push(
                muted_line(
                    "project-trust-files-changed",
                    TRUST_PROJECT_FILES_CHANGED,
                    cx,
                )
                .into_any_element(),
            );
        }
        if failed {
            lines.push(
                muted_line("project-trust-failed", TRUST_PROJECT_FAILED, cx).into_any_element(),
            );
        }
        lines.extend(self.details(summary, cx));
        lines
    }

    fn footer(&self, trust_enabled: bool, busy: bool, cx: &App) -> AnyElement {
        let unreadable = matches!(
            self.sheet.read(cx).phase(),
            ProjectTrustPhase::Ready { summary, .. } if !can_trust(summary)
        );
        sheet_footer()
            .child(
                app_button("project-trust-not-now", ButtonRole::Neutral)
                    .label(TRUST_PROJECT_NOT_NOW)
                    .tooltip(TRUST_PROJECT_NOT_NOW_TOOLTIP)
                    .disabled(busy)
                    .on_click(on_controller(
                        &self.controller,
                        LibrarySessionController::dismiss_project_trust,
                    )),
            )
            // The shortcut is named in the Copy button's tooltip, so it is never read as Not now's.
            .child(
                app_button("project-trust-confirm", ButtonRole::Primary)
                    .tooltip_with_action(
                        TRUST_PROJECT_CONFIRM_TOOLTIP,
                        &ConfirmProjectTrust,
                        Some(PROJECT_TRUST_CONTEXT),
                    )
                    .label(if busy {
                        TRUST_PROJECT_BUSY
                    } else {
                        TRUST_PROJECT_CONFIRM
                    })
                    .loading(busy)
                    .disabled(!trust_enabled)
                    .when(unreadable, |button| {
                        button.tooltip(TRUST_PROJECT_UNREADABLE_TOOLTIP)
                    })
                    .on_click(on_controller(
                        &self.controller,
                        LibrarySessionController::trust_project,
                    )),
            )
            .into_any_element()
    }

    pub(crate) fn footer_element(view: &Entity<Self>, cx: &App) -> AnyElement {
        let this = view.read(cx);
        let (trust_enabled, busy) = match this.sheet.read(cx).phase() {
            ProjectTrustPhase::Ready { summary, .. } => (can_trust(summary), false),
            ProjectTrustPhase::Trusting(_) => (false, true),
            ProjectTrustPhase::Closed
            | ProjectTrustPhase::Loading { .. }
            | ProjectTrustPhase::Failed(_) => (false, false),
        };
        let controller = this.controller.clone();
        div()
            .w_full()
            .key_context(PROJECT_TRUST_CONTEXT)
            .on_action(move |_: &ConfirmProjectTrust, window, cx| {
                let _ = controller.update(cx, |controller, cx| {
                    controller.trust_project(window, cx);
                });
            })
            .child(this.footer(trust_enabled, busy, cx))
            .into_any_element()
    }
}

impl Focusable for ProjectTrustSheetView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ProjectTrustSheetView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: Vec<AnyElement> = match self.sheet.read(cx).phase() {
            ProjectTrustPhase::Closed => Vec::new(),
            ProjectTrustPhase::Loading { project, .. } => {
                let label = trust_project_loading(&project.name);
                vec![
                    h_flex()
                        .gap(px(8.))
                        .child(Spinner::new())
                        .child(muted_line("project-trust-loading", label, cx))
                        .into_any_element(),
                ]
            }
            ProjectTrustPhase::Failed(project) => vec![
                h_flex()
                    .gap(px(8.))
                    .child(muted_line(
                        "project-trust-read-error",
                        trust_project_read_error(&project.name),
                        cx,
                    ))
                    .child(
                        app_button("project-trust-retry", ButtonRole::Neutral)
                            .label(TRUST_PROJECT_RETRY)
                            .on_click(on_controller(
                                &self.controller,
                                LibrarySessionController::retry_project_trust,
                            )),
                    )
                    .into_any_element(),
            ],
            ProjectTrustPhase::Ready { summary, failed } => {
                self.summary_content(summary, *failed, cx)
            }
            ProjectTrustPhase::Trusting(summary) => self.summary_content(summary, false, cx),
        };
        v_flex()
            .id("project-trust-sheet")
            .key_context(PROJECT_TRUST_CONTEXT)
            .track_focus(&self.focus)
            .role(Role::Group)
            .aria_label("Trust project")
            .on_action({
                let controller = self.controller.clone();
                move |_: &ConfirmProjectTrust, window, cx| {
                    let _ = controller.update(cx, |controller, cx| {
                        controller.trust_project(window, cx);
                    });
                }
            })
            .gap(px(16.))
            .children(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_ui::primitives::button::binding_keystroke;
    use gpui::AsKeystroke as _;

    #[gpui::test]
    #[allow(clippy::needless_pass_by_ref_mut)] // `#[gpui::test]` context.
    fn trust_takes_command_return_never_a_bare_return(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.bind_keys(crate::keymap::app_key_bindings());
            let keystroke = binding_keystroke(&ConfirmProjectTrust, PROJECT_TRUST_CONTEXT, cx)
                .unwrap_or_else(|| panic!("⌘Return is not bound to Copy"));
            assert_eq!(keystroke.key, "enter");
            assert!(keystroke.modifiers.platform);
            let keymap = cx.key_bindings();
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&ConfirmProjectTrust)
                    .all(|binding| binding
                        .keystrokes()
                        .iter()
                        .all(|keystroke| keystroke.as_keystroke().modifiers.platform)),
                "a binding grants trust without ⌘"
            );
        });
    }
}
