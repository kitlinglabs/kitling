//! The Share sheet's body (docs/marketplace-publishing-plan.md, Desktop) and the changed-there
//! dialog's. One question per step, at most two actions: Export a copy or Add to a
//! marketplace; then the marketplaces as one radio group (arrow keys move, Return adds),
//! Choose another folder and Start a new marketplace, the files the publish writes behind a
//! disclosure, and Cancel with the step's primary action. Done is a status region.

use super::library_session_controller::LibrarySessionController;
use super::publications::ReplaceDialog;
use super::share_sheet::{
    ADD_TO_A_MARKETPLACE, ADD_TO_A_MARKETPLACE_DETAIL, CANCEL, CHOOSE_ANOTHER_FOLDER,
    COULDNT_FIND_MARKETPLACES, Candidates, DONE, EXPORT_A_COPY, EXPORT_A_COPY_DETAIL, FilesPreview,
    LOADING_MARKETPLACES, MAKE_IT_A_MARKETPLACE, MarketplaceRow, MarketplaceStep, NO_MARKETPLACES,
    NOT_A_MARKETPLACE_YET, REPLACE_DETAIL, REPLACE_WITH_YOURS, SHOW_IN_FINDER,
    START_A_NEW_MARKETPLACE, ShareSheet, ShareStep, add_to, added_line, disabled_reason,
    exported_line, files_differ, files_to_add,
};
use crate::routes::library::install_sheet_presenters::RETRY;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::status::{Tone, busy_line, muted_line};
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, Render, Role, SharedString,
    Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::{RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, h_flex,
    skeleton::Skeleton, v_flex,
};
use std::path::PathBuf;

/// The controller's handlers, called from the sheet's buttons.
type Action =
    fn(&mut LibrarySessionController, &mut Window, &mut Context<LibrarySessionController>);

fn on(
    controller: &WeakEntity<LibrarySessionController>,
    action: Action,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let controller = controller.clone();
    move |_, window, cx| {
        let _ = controller.update(cx, |controller, cx| action(controller, window, cx));
    }
}

/// A disclosure: a chevron and `label`, expanded or not; its list shows under it when open.
pub(crate) fn disclosure(
    id: &'static str,
    label: String,
    open: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> gpui_base::Button {
    gpui_base::Button::new(id)
        .self_start()
        .accessibility_label(label.clone())
        .aria_expanded(open)
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().transparent)
        .focus_visible(|style| style.border_color(cx.theme().ring))
        .cursor_pointer()
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size_3(),
                )
                .child(label),
        )
        .on_click(on_click)
}

/// The files a disclosure lists, as paths relative to the clone.
pub(crate) fn file_list(id: &'static str, files: &[PathBuf], cx: &App) -> AnyElement {
    v_flex()
        .id(id)
        .test_support()
        .role(Role::List)
        .pl_4()
        .gap_0p5()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .text_color(cx.theme().muted_foreground)
        .children(files.iter().enumerate().map(|(index, file)| {
            let text = SharedString::from(file.display().to_string());
            div()
                .id((id, index))
                .test_support()
                .role(Role::ListItem)
                .aria_label(text.clone())
                .truncate()
                .child(text)
        }))
        .into_any_element()
}

/// A warning or error said in words beside an icon, never by colour alone.
fn notice(id: &'static str, text: String, tone: Tone, role: Role, cx: &App) -> AnyElement {
    let color = match tone {
        Tone::Error => cx.theme().danger,
        _ => cx.theme().warning,
    };
    h_flex()
        .id(id)
        .test_support()
        .role(role)
        .aria_label(SharedString::from(text.clone()))
        .items_start()
        .gap_2()
        .text_sm()
        .child(
            Icon::new(IconName::TriangleAlert)
                .size_4()
                .flex_none()
                .mt_0p5()
                .text_color(color),
        )
        .child(
            div()
                .min_w_0()
                .text_color(cx.theme().foreground)
                .child(text),
        )
        .into_any_element()
}

/// The buttons at the sheet's foot, right-aligned.
fn footer(buttons: Vec<AnyElement>) -> AnyElement {
    h_flex()
        .w_full()
        .justify_end()
        .gap_2()
        .children(buttons)
        .into_any_element()
}

/// Which part of the sheet a view draws: its body, or the buttons the dialog keeps in view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SheetPart {
    Body,
    Footer,
}

pub(crate) struct ShareSheetView {
    part: SheetPart,
    sheet: Entity<ShareSheet>,
    controller: WeakEntity<LibrarySessionController>,
    focus: FocusHandle,
    _observe: Subscription,
}

impl ShareSheetView {
    pub(crate) fn new(
        part: SheetPart,
        sheet: Entity<ShareSheet>,
        controller: WeakEntity<LibrarySessionController>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&sheet, |_, _, cx| cx.notify());
        Self {
            part,
            sheet,
            controller,
            focus: cx.focus_handle(),
            _observe: observe,
        }
    }

    /// Export a copy or Add to a marketplace.
    fn choose(&self, cx: &App) -> (AnyElement, Vec<AnyElement>) {
        let option = |id: &'static str,
                      title: &'static str,
                      detail: &'static str,
                      icon: IconName,
                      action: Action| {
            app_button(id, ButtonRole::Neutral)
                .w_full()
                .h(px(56.))
                .accessibility_label(title)
                .on_click(on(&self.controller, action))
                .child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .child(Icon::new(icon).size_4().flex_none())
                        .child(
                            v_flex()
                                .items_start()
                                .min_w_0()
                                .child(div().text_sm().font_medium().child(title))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(detail),
                                ),
                        ),
                )
                .into_any_element()
        };
        let body = v_flex()
            .gap_2()
            .child(option(
                "share-export-copy",
                EXPORT_A_COPY,
                EXPORT_A_COPY_DETAIL,
                IconName::ArrowDown,
                LibrarySessionController::share_export_copy,
            ))
            .child(option(
                "share-add-to-marketplace",
                ADD_TO_A_MARKETPLACE,
                ADD_TO_A_MARKETPLACE_DETAIL,
                IconName::Globe,
                LibrarySessionController::share_show_marketplaces,
            ))
            .into_any_element();
        (body, vec![self.cancel()])
    }

    fn cancel(&self) -> AnyElement {
        app_button("share-cancel", ButtonRole::Neutral)
            .label(CANCEL)
            .on_click(on(&self.controller, LibrarySessionController::cancel_share))
            .into_any_element()
    }

    /// A finished step: what happened as a status region, then its buttons.
    fn done(&self, text: String, reveal: bool, cx: &App) -> (AnyElement, Vec<AnyElement>) {
        let mut buttons = Vec::new();
        if reveal {
            buttons.push(
                app_button("share-show-in-finder", ButtonRole::Neutral)
                    .label(SHOW_IN_FINDER)
                    .on_click(on(
                        &self.controller,
                        LibrarySessionController::share_show_in_finder,
                    ))
                    .into_any_element(),
            );
        }
        buttons.push(
            app_button("share-done", ButtonRole::Primary)
                .label(DONE)
                .on_click(on(&self.controller, LibrarySessionController::cancel_share))
                .into_any_element(),
        );
        let body = h_flex()
            .id("share-done-status")
            .test_support()
            .role(Role::Status)
            .aria_label(SharedString::from(text.clone()))
            .items_start()
            .gap_2()
            .text_sm()
            .child(
                Icon::new(IconName::CircleCheck)
                    .size_4()
                    .flex_none()
                    .mt_0p5()
                    .text_color(cx.theme().success),
            )
            .child(div().min_w_0().child(text))
            .into_any_element();
        (body, buttons)
    }

    /// One marketplace as a radio tile: its name, its folder, and why it can't be chosen.
    fn row(&self, index: usize, row: &MarketplaceRow, checked: bool, cx: &App) -> gpui_base::Radio {
        let reason = disabled_reason(&row.status);
        let controller = self.controller.clone();
        let muted = cx.theme().muted_foreground;
        choice(
            ("share-marketplace", index),
            row.name.clone(),
            checked,
            !row.enabled(),
            cx,
        )
        .aria_description(row.description())
        .w_full()
        .px_3()
        .py_2()
        // A row that can't be chosen keeps its reason readable: the muted name says it is
        // unavailable, so the row is not dimmed as a whole.
        .opacity(1.)
        .on_change(move |_, _, _, cx| {
            let _ = controller.update(cx, |controller, cx| {
                controller.share_select_marketplace(index, cx);
            });
        })
        .child(
            v_flex()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_medium()
                        .when(!row.enabled(), |this| this.text_color(muted))
                        .child(row.name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(muted)
                        .child(row.folder()),
                )
                .children(reason.map(|reason| div().text_xs().text_color(muted).child(reason))),
        )
    }

    #[allow(clippy::too_many_lines)] // One sheet step, read top to bottom.
    fn marketplace(&self, step: &MarketplaceStep, cx: &App) -> (AnyElement, Vec<AnyElement>) {
        let none_listed = matches!(&step.candidates, Candidates::Ready(rows) if rows.is_empty());
        let list = match &step.candidates {
            Candidates::Loading => v_flex()
                .id("share-marketplaces-loading")
                .role(Role::Status)
                .aria_label(LOADING_MARKETPLACES)
                .gap_2()
                .children((0..2).map(|_| Skeleton::new().h(px(48.))))
                .into_any_element(),
            Candidates::Failed => h_flex()
                .id("share-marketplaces-failed")
                .role(Role::Status)
                .aria_label(COULDNT_FIND_MARKETPLACES)
                .gap_2()
                .child(muted_line(
                    "share-marketplaces-failed-text",
                    COULDNT_FIND_MARKETPLACES,
                    cx,
                ))
                .child(
                    app_button("share-marketplaces-retry", ButtonRole::Neutral)
                        .label(RETRY)
                        .on_click(on(
                            &self.controller,
                            LibrarySessionController::share_show_marketplaces,
                        )),
                )
                .into_any_element(),
            Candidates::Ready(rows) if rows.is_empty() => {
                muted_line("share-marketplaces-empty", NO_MARKETPLACES, cx)
                    .role(Role::Status)
                    .into_any_element()
            }
            Candidates::Ready(rows) => RadioGroup::new("share-marketplaces")
                .accessibility_label("Marketplaces")
                .flex()
                .flex_col()
                .gap_1()
                .radios(
                    rows.iter()
                        .enumerate()
                        .map(|(index, row)| self.row(index, row, step.selected == Some(index), cx)),
                )
                .into_any_element(),
        };
        let selected = step.selected_row();
        let not_yet = selected.is_some_and(|row| {
            row.status == runtime::marketplace_publish::CandidateStatus::NotAMarketplaceYet
        });
        let files = match (&step.files, selected) {
            (FilesPreview::Ready(files), Some(_)) if !files.is_empty() => Some(files.clone()),
            _ => None,
        };
        let controller = self.controller.clone();
        let primary_label = match selected {
            Some(_) if not_yet => MAKE_IT_A_MARKETPLACE.to_owned(),
            Some(row) => add_to(&row.name),
            None => add_to("marketplace"),
        };
        let any_choice = step.rows().iter().any(MarketplaceRow::enabled);
        let mut buttons = vec![self.cancel()];
        // With nothing that can be chosen, the only way on is a folder picker.
        if any_choice {
            buttons.push(
                app_button("share-publish", ButtonRole::Primary)
                    .label(primary_label)
                    .loading(step.busy)
                    .disabled(selected.is_none() || step.busy)
                    .on_click(on(
                        &self.controller,
                        LibrarySessionController::share_publish,
                    ))
                    .into_any_element(),
            );
        }
        let body = v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(super::share_sheet::MARKETPLACE_LINE),
            )
            .child(list)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        app_button("share-choose-folder", ButtonRole::Neutral)
                            .label(if none_listed {
                                super::share_sheet::CHOOSE_A_FOLDER
                            } else {
                                CHOOSE_ANOTHER_FOLDER
                            })
                            .small()
                            .disabled(step.busy)
                            .on_click(on(
                                &self.controller,
                                LibrarySessionController::share_choose_folder,
                            )),
                    )
                    .child(
                        // With no marketplace on this Mac, starting one is the way on.
                        app_button(
                            "share-start-marketplace",
                            if none_listed {
                                ButtonRole::Primary
                            } else {
                                ButtonRole::Neutral
                            },
                        )
                        .label(START_A_NEW_MARKETPLACE)
                        .small()
                        .disabled(step.busy)
                        .on_click(on(
                            &self.controller,
                            LibrarySessionController::share_start_marketplace,
                        )),
                    ),
            )
            .when(not_yet, |this| {
                this.child(notice(
                    "share-not-a-marketplace",
                    NOT_A_MARKETPLACE_YET.to_owned(),
                    Tone::Warning,
                    Role::Status,
                    cx,
                ))
            })
            .when_some(files, |this, files| {
                let open = step.files_open;
                this.child(
                    v_flex()
                        .gap_1()
                        .child(disclosure(
                            "share-files",
                            files_to_add(files.len()),
                            open,
                            move |_, _, cx| {
                                let _ = controller.update(cx, |controller, cx| {
                                    controller.share_toggle_files(cx);
                                });
                            },
                            cx,
                        ))
                        .when(open, |this| {
                            this.child(file_list("share-file-list", &files, cx))
                        }),
                )
            })
            .when_some(step.error.clone(), |this, error| {
                this.child(notice("share-error", error, Tone::Error, Role::Alert, cx))
            })
            .into_any_element();
        (body, buttons)
    }
}

impl Focusable for ShareSheetView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ShareSheetView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step = self.sheet.read(cx).step().clone();
        let (body, buttons) = match &step {
            ShareStep::Closed => (div().into_any_element(), Vec::new()),
            ShareStep::Choose => self.choose(cx),
            ShareStep::Exporting => (
                busy_line("share-exporting", "Saving a copy", cx).into_any_element(),
                vec![self.cancel()],
            ),
            ShareStep::Exported(path) => self.done(exported_line(path), true, cx),
            ShareStep::ExportFailed(error) => (
                notice("share-error", error.clone(), Tone::Error, Role::Alert, cx),
                vec![
                    self.cancel(),
                    app_button("share-export-again", ButtonRole::Primary)
                        .label(RETRY)
                        .on_click(on(
                            &self.controller,
                            LibrarySessionController::share_export_copy,
                        ))
                        .into_any_element(),
                ],
            ),
            ShareStep::Marketplace(step) => self.marketplace(step, cx),
            ShareStep::Added {
                name, wrote_files, ..
            } => self.done(added_line(name, *wrote_files), true, cx),
        };
        match self.part {
            SheetPart::Body => div()
                .id("share-sheet")
                .track_focus(&self.focus)
                .w_full()
                .child(body),
            // The dialog keeps its footer in view while the body scrolls.
            SheetPart::Footer => div()
                .id("share-sheet-footer")
                .w_full()
                .child(footer(buttons)),
        }
    }
}

/// The changed-there dialog's body: what differs behind a disclosure, why Replace failed, and
/// Cancel / Replace with yours.
pub(crate) struct ReplaceDialogView {
    dialog: Entity<ReplaceDialog>,
    controller: WeakEntity<LibrarySessionController>,
    _observe: Subscription,
}

impl ReplaceDialogView {
    pub(crate) fn new(
        dialog: Entity<ReplaceDialog>,
        controller: WeakEntity<LibrarySessionController>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&dialog, |_, _, cx| cx.notify());
        Self {
            dialog,
            controller,
            _observe: observe,
        }
    }
}

impl Render for ReplaceDialogView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = self.dialog.read(cx);
        let files = match dialog.files() {
            FilesPreview::Ready(files) if !files.is_empty() => Some(files.clone()),
            _ => None,
        };
        let open = dialog.files_open();
        let busy = dialog.busy();
        let error = dialog.error().map(ToOwned::to_owned);
        let toggle = self.dialog.downgrade();
        v_flex()
            .id("replace-dialog-body")
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(REPLACE_DETAIL),
            )
            .when_some(files, |this, files| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(disclosure(
                            "replace-files",
                            files_differ(files.len()),
                            open,
                            move |_, _, cx| {
                                let _ = toggle.update(cx, ReplaceDialog::toggle_files);
                            },
                            cx,
                        ))
                        .when(open, |this| {
                            this.child(file_list("replace-file-list", &files, cx))
                        }),
                )
            })
            .when_some(error, |this, error| {
                this.child(notice("replace-error", error, Tone::Error, Role::Alert, cx))
            })
            .child(footer(vec![
                app_button("replace-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(on(
                        &self.controller,
                        LibrarySessionController::cancel_replace,
                    ))
                    .into_any_element(),
                app_button("replace-with-yours", ButtonRole::Primary)
                    .label(REPLACE_WITH_YOURS)
                    .loading(busy)
                    .disabled(busy)
                    .on_click(on(
                        &self.controller,
                        LibrarySessionController::replace_with_yours,
                    ))
                    .into_any_element(),
            ]))
    }
}
