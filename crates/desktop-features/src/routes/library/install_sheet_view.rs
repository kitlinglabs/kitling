//! The Install sheet's body and footer (design spec S2, and the permission review that shares
//! them), for a skill folder and a command-line trust request. Each observes [`InstallSheet`].
//! The body renders the source line, where it goes, one row per file that needs decisions with a
//! question for its script and one for its permissions (nothing preselected), and Show details
//! for an install. The footer stays in view while the body scrolls.
//!
//! Granting is a trust decision, so the primary activates by click, Space on the focused button,
//! or ⌘Return. A bare Return reaches the dialog's confirm handler, which does nothing; Escape
//! cancels.

use super::add_from_git_view::on_controller;
use super::install_sheet::{
    ClashAnswer, InstallAnswer, InstallPhase, InstallPlace, InstallSheet, NameClash, SheetSource,
    SheetSubject,
};
use super::install_sheet_presenters::{
    ALL_PROJECTS, ALLOW, APPROVE_BUSY, APPROVE_CONFIRM, APPROVE_FAILED, CHANGE, CONFIRM_KEY_TIP,
    DECISION_REQUIRED, DECLINE, DESCRIPTION, DONE, DONT_ALLOW, FILES, FLAGS, INSTALL_BUSY,
    INSTALL_CANCEL, INSTALL_CONFIRM, INSTALL_FAILED, LIBRARY_ONLY, NOTHING_TO_APPROVE,
    REQUESTED_FROM_CLI, RETRY, SOURCE_CHANGED, TRY_AGAIN, WHERE_IT_GOES, adds_line,
    decision_heading, details_label, file_line, flag_line, harnesses_can_run, honesty_line,
    install_loading, install_place, install_place_menu_label, permission_label, read_failure_line,
    refusal_line, source_line, unanswered_line,
};
use super::install_sheet_presenters::{
    ALREADY_HAVE_IT, CLOSE, KEEP_BOTH, REPLACE_YOURS, archive_line, keep_both_line,
    name_taken_line, replace_unavailable_line,
};
use super::library_session_controller::LibrarySessionController;
use crate::actions::ConfirmInstall;
use desktop_app::catalog::ReadFailure;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{busy_line, muted_line};
use domain::harness::HarnessId;
use domain::trust::{FileApproval, visible_text};
use engine::install_preview::{InstallDecision, InstallPreview, PreviewTarget};
use gpui::{
    AnyElement, App, Axis, Context, Entity, FocusHandle, Focusable, FontWeight, Render, Role,
    SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::{RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Side, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    collapsible::Collapsible,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    skeleton::Skeleton,
    tooltip::Tooltip,
    v_flex,
};

/// One place in the sheet's place menu, checked when the install goes there.
fn place_item(
    label: String,
    checked: bool,
    place: InstallPlace,
    controller: &WeakEntity<LibrarySessionController>,
) -> PopupMenuItem {
    let controller = controller.clone();
    PopupMenuItem::new(label)
        .checked(checked)
        .on_click(move |_, window, cx| {
            let _ = controller.update(cx, |controller, cx| {
                controller.choose_install_place(place.clone(), window, cx);
            });
        })
}

/// A Target's line in "Where it goes": its label, and for a Target whose skills folder is a
/// link to another harness's ("Shared · Claude Code · reads Codex's folder") that it gets that
/// harness's one copy.
pub(crate) fn preview_target_label(target: &PreviewTarget) -> String {
    let label = visible_text(&target.label);
    match target.reads_folder_of {
        Some(owner) => format!("{label} · {}", reads_folder_text(owner)),
        None => label,
    }
}

/// "reads Codex's folder": a Target that gets `owner`'s one copy through its own folder.
pub(crate) fn reads_folder_text(owner: domain::harness::HarnessId) -> String {
    format!(
        "reads {}'s folder",
        runtime::harness_catalog::display_name(owner)
    )
}

/// "Where it goes": one checkbox per Target that receives what is installed, checked unless
/// the user deselected it, and `none_line` once none is.
pub(crate) fn targets_section(
    id: &'static str,
    targets: &[PreviewTarget],
    none_line: &'static str,
    receives: impl Fn(&str) -> bool,
    busy: bool,
    toggle: impl Fn(&str, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let mut lines = targets
        .iter()
        .enumerate()
        .map(|(index, target)| {
            let target_id = target.target_id.clone();
            let toggle = toggle.clone();
            Checkbox::new((id, index))
                .small()
                .checked(receives(&target.target_id))
                .disabled(busy)
                .label(preview_target_label(target))
                .on_click(move |_, _, cx| toggle(&target_id, cx))
                .into_any_element()
        })
        .collect::<Vec<_>>();
    if targets.iter().all(|target| !receives(&target.target_id)) {
        lines.push(
            muted_line(SharedString::from(format!("{id}-none")), none_line, cx).into_any_element(),
        );
    }
    InstallSheetView::section(WHERE_IT_GOES, lines, cx)
}

/// The key context that binds ⌘Return to [`ConfirmInstall`].
pub(crate) const INSTALL_CONTEXT: &str = "InstallSheet";

/// The sheet body: observes the sheet state and reports choices to the session controller.
pub(crate) struct InstallSheetView {
    sheet: Entity<InstallSheet>,
    controller: WeakEntity<LibrarySessionController>,
    focus: FocusHandle,
    _observe: Subscription,
}

impl InstallSheetView {
    pub(crate) fn new(
        sheet: Entity<InstallSheet>,
        controller: WeakEntity<LibrarySessionController>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // A disabled button drops focus; bring it back so Escape and ⌘Return keep working.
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

    fn mono_line(text: impl Into<SharedString>, cx: &App) -> AnyElement {
        div()
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .child(text.into())
            .into_any_element()
    }

    /// One question: its plain sentence and Allow / Don't allow.
    fn question(
        &self,
        id: usize,
        label: String,
        questions: &[FileApproval],
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let sheet = self.sheet.read(cx);
        let answer = questions
            .first()
            .and_then(|first| sheet.answer(first))
            .filter(|first| {
                questions
                    .iter()
                    .all(|question| sheet.answer(question) == Some(*first))
            });
        let accessible = if answer.is_none() {
            format!("{label}, {DECISION_REQUIRED}")
        } else {
            label.clone()
        };
        let options = [
            (InstallAnswer::Allow, ALLOW),
            (InstallAnswer::DontAllow, DONT_ALLOW),
        ];
        v_flex()
            .gap(px(6.))
            .child(div().text_sm().child(label))
            .child(
                RadioGroup::new(("install-question", id))
                    .accessibility_label(accessible)
                    .axis(Axis::Horizontal)
                    .flex()
                    .gap_1()
                    .radios(
                        options
                            .into_iter()
                            .enumerate()
                            .map(|(option, (value, text))| {
                                let sheet = self.sheet.clone();
                                let questions = questions.to_vec();
                                choice(
                                    ("install-question-option", id * 2 + option),
                                    text,
                                    answer == Some(value),
                                    busy,
                                    cx,
                                )
                                .h(px(28.))
                                .px_3()
                                .flex()
                                .items_center()
                                .text_sm()
                                .on_change(move |_, _, _, cx| {
                                    sheet.update(cx, |sheet, cx| {
                                        for question in &questions {
                                            sheet.set_answer(question.clone(), value, cx);
                                        }
                                    });
                                })
                                .child(text)
                            }),
                    ),
            )
            .into_any_element()
    }

    /// One file and its question.
    fn decision(
        &self,
        index: usize,
        decision: &InstallDecision,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let question = decision
            .permissions_approval()
            .zip(decision.permissions.as_ref())
            .map(|(question, ask)| {
                self.question(
                    index,
                    permission_label(None, ask),
                    std::slice::from_ref(&question),
                    busy,
                    cx,
                )
            });
        v_flex()
            .id(("install-decision", index))
            .role(Role::Group)
            .aria_label(decision_heading(decision))
            .gap(px(8.))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("⚑ {}", decision_heading(decision))),
            )
            .children(question)
            .into_any_element()
    }

    /// One line and the control that changes it.
    fn summary_row(
        id: &'static str,
        line: String,
        button: &'static str,
        toggle: impl Fn(&mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        h_flex()
            .gap(px(8.))
            .items_center()
            .justify_between()
            .child(div().min_w_0().child(muted_line(
                SharedString::from(format!("{id}-line")),
                line,
                cx,
            )))
            .child(
                app_button(id, ButtonRole::Neutral)
                    .label(button)
                    .on_click(move |_, _, cx| toggle(cx)),
            )
            .into_any_element()
    }

    /// The harnesses receiving the install, each once, in the order the Targets list them.
    fn receiving(&self, preview: &InstallPreview, cx: &App) -> Vec<HarnessId> {
        let sheet = self.sheet.read(cx);
        let mut harnesses = Vec::new();
        for target in &preview.targets {
            if sheet.receives(&target.target_id) && !harnesses.contains(&target.harness) {
                harnesses.push(target.harness);
            }
        }
        harnesses
    }

    /// Where it goes: "Adds to Claude Code and Codex" with Change, which opens a checkbox per
    /// Target in place.
    fn adds(&self, preview: &InstallPreview, busy: bool, cx: &Context<Self>) -> Vec<AnyElement> {
        let sheet = self.sheet.read(cx);
        let open = sheet.targets_open();
        let toggle = self.sheet.clone();
        let receiving = self.receiving(preview, cx);
        let mut lines = vec![
            v_flex()
                .gap(px(4.))
                .child(Self::summary_row(
                    "install-where",
                    adds_line(&receiving),
                    if open { DONE } else { CHANGE },
                    move |cx| toggle.update(cx, InstallSheet::toggle_targets),
                    cx,
                ))
                .children(
                    harnesses_can_run(receiving.len())
                        .map(|line| muted_line("install-where-harnesses", line, cx)),
                )
                .into_any_element(),
        ];
        if open {
            let state = self.sheet.clone();
            lines.push(targets_section(
                "install-target",
                &preview.targets,
                LIBRARY_ONLY,
                |target_id| sheet.receives(target_id),
                busy,
                move |target_id, cx| {
                    state.update(cx, |sheet, cx| sheet.toggle_target(target_id, cx));
                },
                cx,
            ));
        }
        lines
    }

    fn section(title: &'static str, lines: Vec<AnyElement>, cx: &App) -> AnyElement {
        v_flex()
            .gap(px(4.))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(title),
            )
            .children(lines)
            .into_any_element()
    }

    fn details(&self, preview: &InstallPreview, cx: &Context<Self>) -> AnyElement {
        let sheet = self.sheet.read(cx);
        let open = sheet.details_open();
        let toggle = self.sheet.clone();
        let button = Collapsible::new()
            .open(open)
            .gap(px(8.))
            // In a row, so it stays its own width as on Discover's details, not the sheet's.
            .child(
                h_flex().child(
                    app_button("install-details", ButtonRole::Neutral)
                        .label(details_label(preview, open))
                        .on_click(move |_, _, cx| {
                            toggle.update(cx, InstallSheet::toggle_details);
                        }),
                ),
            );
        // Closed, it draws none of its lines: one per file and flag is not built to be dropped.
        if !open {
            return button.into_any_element();
        }
        let flags = preview
            .flags
            .iter()
            .map(|flag| Self::mono_line(flag_line(flag), cx))
            .collect();
        let files = preview
            .files
            .iter()
            .map(|file| Self::mono_line(file_line(file), cx))
            .collect();
        button
            .content(
                v_flex()
                    .id("install-details-content")
                    .gap(px(12.))
                    .when(!preview.flags.is_empty(), |this| {
                        this.child(Self::section(FLAGS, flags, cx))
                    })
                    .child(Self::section(FILES, files, cx))
                    .child(Self::section(
                        DESCRIPTION,
                        preview
                            .description
                            .lines()
                            .map(|line| Self::mono_line(visible_text(line), cx))
                            .collect(),
                        cx,
                    ))
                    .child(muted_line("install-honesty", honesty_line(preview), cx)),
            )
            .into_any_element()
    }

    /// The empty state or refusal in plain words.
    fn refused(refusal: &engine::install_preview::InstallRefusal, cx: &App) -> Vec<AnyElement> {
        let line = refusal_line(refusal);
        vec![
            muted_line("install-refused", line, cx)
                .role(Role::Status)
                .into_any_element(),
        ]
    }

    /// The muted source address, then where the install goes. While Projects exist and the
    /// sheet is not answering a command-line request, the place is a menu that changes it.
    fn source_header(&self, subject: &SheetSubject, cx: &Context<Self>) -> AnyElement {
        let address = div()
            .min_w_0()
            .truncate()
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .text_color(cx.theme().muted_foreground);
        let line = self
            .sheet
            .read(cx)
            .archive_name()
            .map_or_else(|| source_line(subject), |name| archive_line(&name));
        let Some(place) = install_place(subject) else {
            return address.child(line).into_any_element();
        };
        // Only trusted Projects take installs; offering another would end in a refusal.
        let projects = self
            .controller
            .upgrade()
            .and_then(|controller| {
                controller
                    .read(cx)
                    .library_route()
                    .read(cx)
                    .model()
                    .library_status_read_model
                    .clone()
            })
            .map_or_default(|status| {
                status
                    .projects
                    .iter()
                    .filter(|project| project.trusted)
                    .cloned()
                    .collect::<Vec<_>>()
            });
        if projects.is_empty() || self.sheet.read(cx).request().is_some() {
            return address
                .child(format!("{line} · {place}"))
                .into_any_element();
        }
        let chosen = subject
            .install_preview()
            .and_then(|preview| preview.project_id.clone());
        let controller = self.controller.clone();
        let picker = Button::new("install-place")
            .ghost()
            .xsmall()
            .label(place.clone())
            .dropdown_caret(true)
            .accessibility_label(install_place_menu_label(&place))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.check_side(Side::Right).item(place_item(
                    ALL_PROJECTS.into(),
                    chosen.is_none(),
                    InstallPlace::AllProjects,
                    &controller,
                ));
                for project in &projects {
                    menu = menu.item(place_item(
                        visible_text(&project.name),
                        chosen.as_deref() == Some(project.id.as_str()),
                        InstallPlace::Project(project.id.clone()),
                        &controller,
                    ));
                }
                menu
            });
        h_flex()
            .min_w_0()
            .gap_1()
            .child(address.child(format!("{line} ·")))
            .child(picker)
            .into_any_element()
    }

    /// A taken name: the same files say so; other files ask Keep both or Replace yours, neither
    /// chosen, before Install is enabled.
    fn name_clash(
        &self,
        preview: &InstallPreview,
        busy: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let clash = NameClash::of(preview)?;
        let NameClash::Taken { replaceable } = clash else {
            return Some(
                muted_line("install-same-files", ALREADY_HAVE_IT, cx)
                    .role(Role::Status)
                    .into_any_element(),
            );
        };
        let label = name_taken_line(&preview.name);
        let answer = self.sheet.read(cx).clash_answer();
        let accessible = if answer.is_none() {
            format!("{}, {DECISION_REQUIRED}", label.trim_end_matches('.'))
        } else {
            label.clone()
        };
        // Why Replace yours can't be chosen, from the preview's own reason.
        let unavailable = match preview.replaceable {
            Some(Err(reason)) if !replaceable => Some(SharedString::from(
                replace_unavailable_line(&preview.name, reason),
            )),
            _ => None,
        };
        let added_as = (answer == Some(ClashAnswer::KeepBoth))
            .then(|| preview.keep_both_slug.as_deref().map(keep_both_line))
            .flatten();
        let options = [
            (ClashAnswer::KeepBoth, KEEP_BOTH, false),
            (ClashAnswer::ReplaceYours, REPLACE_YOURS, !replaceable),
        ];
        Some(
            v_flex()
                .id("install-name-clash")
                .gap(px(6.))
                .child(div().text_sm().child(label))
                .child(
                    RadioGroup::new("install-name-clash-answer")
                        .accessibility_label(accessible)
                        .axis(Axis::Horizontal)
                        .flex()
                        .gap_1()
                        .radios(options.into_iter().enumerate().map(
                            |(index, (value, text, unavailable_option))| {
                                let sheet = self.sheet.clone();
                                choice(
                                    ("install-name-clash-option", index),
                                    text,
                                    answer == Some(value),
                                    busy || unavailable_option,
                                    cx,
                                )
                                .h(px(28.))
                                .px_3()
                                .flex()
                                .items_center()
                                .text_sm()
                                .on_change(move |_, _, _, cx| {
                                    sheet.update(cx, |sheet, cx| sheet.set_clash_answer(value, cx));
                                })
                                .when_some(
                                    unavailable.clone().filter(|_| unavailable_option),
                                    |radio, reason| {
                                        radio.tooltip(move |window, cx| {
                                            Tooltip::new(reason.clone()).build(window, cx)
                                        })
                                    },
                                )
                                .child(text)
                            },
                        )),
                )
                .children(
                    unavailable
                        .map(|reason| muted_line("install-name-clash-unavailable", reason, cx)),
                )
                .children(added_as.map(|line| muted_line("install-name-clash-added-as", line, cx)))
                .into_any_element(),
        )
    }

    /// The last decision changed nothing: why, with Retry unless no retry can change it. The
    /// person's own Install or Approve failed, so it is an alert, named by why.
    fn failed_line(
        &self,
        subject: &SheetSubject,
        refused: Option<&'static str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let line = refused.unwrap_or(match subject {
            SheetSubject::Install(_) => INSTALL_FAILED,
            SheetSubject::Approve(_) => APPROVE_FAILED,
        });
        h_flex()
            .id("install-failed")
            .test_support()
            .role(Role::Alert)
            .aria_label(line)
            .gap(px(8.))
            .child(muted_line("install-failed-text", line, cx))
            .when(refused.is_none(), |this| {
                this.child(
                    app_button("install-failed-retry", ButtonRole::Neutral)
                        .label(RETRY)
                        .on_click(on_controller(
                            &self.controller,
                            LibrarySessionController::confirm_sheet,
                        )),
                )
            })
            .into_any_element()
    }

    fn subject_content(
        &self,
        subject: &SheetSubject,
        failed: bool,
        busy: bool,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let sheet = self.sheet.read(cx);
        let mut lines = vec![self.source_header(subject, cx)];
        if sheet.request().is_some() {
            lines.push(
                h_flex()
                    .id("install-request")
                    .gap(px(8.))
                    .child(muted_line("install-request-text", REQUESTED_FROM_CLI, cx))
                    .child(
                        app_button("install-request-decline", ButtonRole::Neutral)
                            .label(DECLINE)
                            .disabled(busy)
                            .on_click(on_controller(
                                &self.controller,
                                LibrarySessionController::decline_trust_request,
                            )),
                    )
                    .into_any_element(),
            );
        }
        if let Some(preview) = subject.install_preview() {
            if let Some(clash) = self.name_clash(preview, busy, cx) {
                lines.push(clash);
            }
            // The same files install nothing, so nothing goes anywhere.
            if NameClash::of(preview) == Some(NameClash::SameFiles) {
                return lines;
            }
            lines.extend(self.adds(preview, busy, cx));
        }
        if sheet.source_changed() || sheet.request_is_stale() {
            lines.push(muted_line("install-source-changed", SOURCE_CHANGED, cx).into_any_element());
        }
        if failed {
            lines.push(self.failed_line(subject, sheet.confirm_refusal(), cx));
        }
        if subject.decisions().is_empty() && matches!(subject, SheetSubject::Approve(_)) {
            lines.push(
                muted_line("install-nothing-to-approve", NOTHING_TO_APPROVE, cx).into_any_element(),
            );
        }
        lines.extend(
            subject
                .decisions()
                .iter()
                .enumerate()
                .map(|(index, decision)| self.decision(index, decision, busy, cx)),
        );
        if let Some(preview) = subject.install_preview() {
            lines.push(self.details(preview, cx));
        }
        lines
    }
}

impl Focusable for InstallSheetView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for InstallSheetView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (content, approve): (Vec<AnyElement>, bool) = match self.sheet.read(cx).phase() {
            InstallPhase::Closed => (Vec::new(), false),
            InstallPhase::Loading(source @ SheetSource::Archive { .. }) => (
                vec![busy_line("install-loading", install_loading(source), cx).into_any_element()],
                false,
            ),
            InstallPhase::Loading(source) => (
                vec![
                    v_flex()
                        .id("install-loading")
                        .role(Role::Status)
                        .aria_label(install_loading(source))
                        .gap(px(12.))
                        .child(Skeleton::new().h(px(20.)).w(px(220.)))
                        .children((0..2).map(|_| Skeleton::new().h(px(48.))))
                        .into_any_element(),
                ],
                matches!(source, SheetSource::Resource(_)),
            ),
            InstallPhase::Failed { source, failure } => (
                vec![
                    // The sheet cannot go on without what it failed to read, so this is an
                    // alert, as a failed install is.
                    h_flex()
                        .id("install-read-failed")
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(read_failure_line(source, failure))
                        .gap(px(8.))
                        .child(muted_line(
                            "install-read-failed-text",
                            read_failure_line(source, failure),
                            cx,
                        ))
                        .when(*failure == ReadFailure::NeedsGit, |this| {
                            this.child(
                                app_button("install-install-tools", ButtonRole::Neutral)
                                    .label(super::add_from_git::Recovery::InstallTools.label())
                                    .on_click(|_, _, cx| {
                                        LibrarySessionController::install_command_line_tools(cx);
                                    }),
                            )
                        })
                        .child(
                            app_button("install-retry", ButtonRole::Neutral)
                                .label(if *failure == ReadFailure::Offline {
                                    RETRY
                                } else {
                                    TRY_AGAIN
                                })
                                .on_click(on_controller(
                                    &self.controller,
                                    LibrarySessionController::retry_install,
                                )),
                        )
                        .into_any_element(),
                ],
                matches!(source, SheetSource::Resource(_)),
            ),
            InstallPhase::Refused { refusal, .. } => (Self::refused(refusal, cx), false),
            InstallPhase::Ready { subject, outcome } => (
                self.subject_content(subject, outcome.failed(), false, cx),
                matches!(subject, SheetSubject::Approve(_)),
            ),
            InstallPhase::Busy(subject) => (
                self.subject_content(subject, false, true, cx),
                matches!(subject, SheetSubject::Approve(_)),
            ),
        };
        v_flex()
            .id("install-sheet")
            .key_context(INSTALL_CONTEXT)
            .track_focus(&self.focus)
            .role(Role::Group)
            .aria_label(if approve {
                "Review permissions"
            } else {
                "Install"
            })
            .on_action({
                let controller = self.controller.clone();
                move |_: &ConfirmInstall, window, cx| {
                    let _ = controller.update(cx, |controller, cx| {
                        controller.confirm_sheet(window, cx);
                    });
                }
            })
            .gap(px(16.))
            .children(content)
    }
}

/// The sheet's footer, outside the part that scrolls: what still needs answering, Cancel, and the
/// primary. Its own view, so ⌘Return works with focus on its buttons too.
pub(crate) struct InstallSheetFooter {
    sheet: Entity<InstallSheet>,
    controller: WeakEntity<LibrarySessionController>,
    /// The primary, so ⌘Return works with focus on it.
    primary: FocusHandle,
    _observe: Subscription,
}

impl InstallSheetFooter {
    pub(crate) fn new(
        sheet: Entity<InstallSheet>,
        controller: WeakEntity<LibrarySessionController>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&sheet, |_, _, cx| cx.notify());
        Self {
            sheet,
            controller,
            primary: cx.focus_handle(),
            _observe: observe,
        }
    }
}

impl Render for InstallSheetFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sheet = self.sheet.read(cx);
        let phase = sheet.phase();
        let busy = matches!(phase, InstallPhase::Busy(_));
        let approve = match phase {
            InstallPhase::Ready { subject, .. } | InstallPhase::Busy(subject) => {
                matches!(subject, SheetSubject::Approve(_))
            }
            InstallPhase::Loading(source) | InstallPhase::Failed { source, .. } => {
                matches!(source, SheetSource::Resource(_))
            }
            InstallPhase::Closed | InstallPhase::Refused { .. } => false,
        };
        let unanswered = sheet.unanswered();
        let enabled = sheet.can_confirm();
        // Nothing here can ever install: the refusal offers its own recovery, and Close closes.
        // The same files install nothing either.
        let refused = matches!(phase, InstallPhase::Refused { .. })
            || sheet.name_clash() == Some(NameClash::SameFiles);
        let label = match (approve, busy) {
            (false, false) => INSTALL_CONFIRM.to_owned(),
            (false, true) => INSTALL_BUSY.to_owned(),
            (true, false) => APPROVE_CONFIRM.to_owned(),
            (true, true) => APPROVE_BUSY.to_owned(),
        };
        h_flex()
            .id("install-footer")
            .key_context(INSTALL_CONTEXT)
            .on_action({
                let controller = self.controller.clone();
                move |_: &ConfirmInstall, window, cx| {
                    let _ = controller.update(cx, |controller, cx| {
                        controller.confirm_sheet(window, cx);
                    });
                }
            })
            .pt(px(16.))
            .gap(px(8.))
            .items_center()
            .child(
                div()
                    .id("install-unanswered")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    // A status only while it has something to say: an empty one is an unnamed
                    // region assistive technology stops on for nothing.
                    .when(unanswered > 0 && !busy, |this| {
                        let line = unanswered_line(unanswered);
                        this.role(Role::Status)
                            .aria_label(line.clone())
                            .child(announce("install-unanswered", line.clone()))
                            .child(muted_line("install-unanswered-text", line, cx))
                    }),
            )
            .child(
                app_button("install-cancel", ButtonRole::Neutral)
                    .label(if refused { CLOSE } else { INSTALL_CANCEL })
                    .disabled(busy)
                    .on_click(on_controller(
                        &self.controller,
                        LibrarySessionController::dismiss_install,
                    )),
            )
            .when(!refused, |this| {
                this.child(
                    app_button("install-confirm", ButtonRole::Primary)
                        .label(label)
                        .track_focus(&self.primary)
                        .loading(busy)
                        .disabled(!enabled)
                        .when(enabled, |button| button.tooltip(CONFIRM_KEY_TIP))
                        .on_click(on_controller(
                            &self.controller,
                            LibrarySessionController::confirm_sheet,
                        )),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_ui::primitives::button::binding_keystroke;
    use gpui::AsKeystroke as _;

    /// Installing takes ⌘Return; no binding installs on a bare Return.
    #[gpui::test]
    #[allow(clippy::needless_pass_by_ref_mut)] // `#[gpui::test]` context.
    fn install_takes_command_return_never_a_bare_return(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.bind_keys(crate::keymap::app_key_bindings());
            let keystroke = binding_keystroke(&ConfirmInstall, INSTALL_CONTEXT, cx)
                .unwrap_or_else(|| panic!("⌘Return is not bound to Install"));
            assert_eq!(keystroke.key, "enter");
            assert!(keystroke.modifiers.platform);
            let keymap = cx.key_bindings();
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&ConfirmInstall)
                    .all(|binding| binding
                        .keystrokes()
                        .iter()
                        .all(|keystroke| keystroke.as_keystroke().modifiers.platform)),
                "a binding installs without ⌘"
            );
        });
    }

    /// An install that changed nothing interrupts as an alert, named by why it failed.
    #[gpui::test]
    fn a_failed_install_is_an_alert_named_by_why(cx: &mut gpui::TestAppContext) {
        use crate::routes::library::install_sheet::tests::{preview, question};
        use domain::trust::ApprovalKind;
        cx.update(gpui_component::init);
        let sheet = cx.new(|_| InstallSheet::default());
        sheet.update(cx, |sheet, cx| {
            let read = sheet.begin_loading(
                SheetSource::Folder("/skills/release-notes".into()),
                None,
                cx,
            );
            sheet.receive(
                &read,
                Ok(Ok(SheetSubject::Install(Box::new(preview())))),
                cx,
            );
            sheet.set_answer(
                question(ApprovalKind::Permissions),
                InstallAnswer::DontAllow,
                cx,
            );
            assert!(
                sheet.begin_confirm(cx).is_some(),
                "every question is answered"
            );
            sheet.confirm_failed(cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            InstallSheetView::new(sheet, WeakEntity::new_invalid(), window, cx)
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let failed = desktop_ui::rendered_node(window, "install-failed");
            assert_eq!(failed.role(), Some(Role::Alert));
            assert_eq!(failed.label(), Some(INSTALL_FAILED));
        });
    }
}
