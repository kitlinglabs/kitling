//! The Delete sheet's body and buttons (docs/library-clarity-plan.md, Phase 2): one sentence
//! naming where a delete removes from, the folders under it, what stops it, and Cancel beside
//! the kind's Delete or Check again. Focus starts on Cancel.

use crate::routes::library::share_sheet_view::disclosure;
use crate::routes::resources::delete_sheet_presenters::{
    CANCEL, CHANGED_SINCE_OPENED, CHECK_AGAIN, CHECKING, FolderRow, SHOW_IN_FINDER, SheetAction,
    SheetBody, TRY_AGAIN, show_folders,
};
use crate::routes::resources::resource_route::ResourceRoute;
use crate::routes::resources::resource_route::delete::sheet::DeleteSheet;
use desktop_ui::primitives::button::ClaimActivationKeys as _;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::busy_line;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Render, Role, SharedString, Subscription,
    WeakEntity, Window, div, prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};

/// The route's handlers, called from the sheet's buttons.
type Action = fn(&ResourceRoute, &mut Window, &mut Context<ResourceRoute>);

fn on(
    route: &WeakEntity<ResourceRoute>,
    action: Action,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let route = route.clone();
    move |_, window, cx| {
        let _ = route.update(cx, |route, cx| action(route, window, cx));
    }
}

/// Which part of the sheet a view draws.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Part {
    Body,
    Footer,
}

pub(crate) struct DeleteSheetView {
    part: Part,
    sheet: Entity<DeleteSheet>,
    route: WeakEntity<ResourceRoute>,
    /// Cancel's focus: where the sheet opens, so Return never deletes by default.
    cancel: FocusHandle,
    _observe: Subscription,
}

impl DeleteSheetView {
    fn new(
        part: Part,
        sheet: Entity<DeleteSheet>,
        route: WeakEntity<ResourceRoute>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&sheet, |_, _, cx| cx.notify());
        Self {
            part,
            sheet,
            route,
            cancel: cx.focus_handle(),
            _observe: observe,
        }
    }

    pub(crate) fn body(
        sheet: Entity<DeleteSheet>,
        route: WeakEntity<ResourceRoute>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(Part::Body, sheet, route, cx)
    }

    pub(crate) fn footer(
        sheet: Entity<DeleteSheet>,
        route: WeakEntity<ResourceRoute>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(Part::Footer, sheet, route, cx)
    }

    pub(crate) const fn cancel_focus(&self) -> &FocusHandle {
        &self.cancel
    }

    /// A line said beside a warning mark, never by colour alone.
    fn warning(id: impl Into<gpui::ElementId>, text: String, cx: &App) -> AnyElement {
        h_flex()
            .id(id)
            .test_support()
            .role(Role::Status)
            .aria_label(SharedString::from(text.clone()))
            .items_start()
            .gap_2()
            .text_sm()
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size_4()
                    .flex_none()
                    .mt_0p5()
                    .text_color(cx.theme().warning),
            )
            .child(div().min_w_0().child(text))
            .into_any_element()
    }

    /// One folder: its path, who reads it, and, when it stops the delete, why and Show in
    /// Finder.
    fn folder(
        id: &'static str,
        index: usize,
        row: &FolderRow,
        reveal: bool,
        cx: &App,
    ) -> AnyElement {
        let mut label = format!("{}, {}", row.path, row.detail);
        if let Some(reason) = &row.reason {
            label = format!("{label}, {reason}");
        }
        let muted = cx.theme().muted_foreground;
        let path = std::path::PathBuf::from(&row.full_path);
        h_flex()
            .id((id, index))
            .test_support()
            .role(Role::ListItem)
            .aria_label(SharedString::from(label))
            .w_full()
            .gap_2()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .truncate()
                            .child(row.path.clone()),
                    )
                    .when(!row.detail.is_empty(), |this| {
                        this.child(div().text_xs().text_color(muted).child(row.detail.clone()))
                    })
                    .when_some(row.reason.clone(), |this, reason| {
                        this.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .text_xs()
                                .child(
                                    Icon::new(IconName::TriangleAlert)
                                        .size_3()
                                        .text_color(cx.theme().warning),
                                )
                                .child(reason),
                        )
                    }),
            )
            .when(reveal, |this| {
                this.child(
                    app_button(("delete-sheet-reveal", index), ButtonRole::Neutral)
                        .small()
                        .label(SHOW_IN_FINDER)
                        .claim_activation_keys(true)
                        .on_click(move |_, _, cx| cx.reveal_path(&path)),
                )
            })
            .into_any_element()
    }

    /// `rows` as a list; `blocking` rows offer Show in Finder.
    fn folder_list(id: &'static str, rows: &[FolderRow], blocking: bool, cx: &App) -> AnyElement {
        v_flex()
            .id(id)
            .test_support()
            .role(Role::List)
            // Wider than a row's own path-to-detail gap, so each folder reads as one group.
            .gap_3()
            .children(
                rows.iter()
                    .enumerate()
                    .map(|(index, row)| Self::folder(id, index, row, blocking, cx)),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // One sheet body, read top to bottom.
    fn render_body(&self, cx: &App) -> AnyElement {
        let sheet = self.sheet.read(cx);
        let changed = sheet.changed();
        let content = match sheet.body() {
            SheetBody::Loading => {
                busy_line("delete-sheet-checking", CHECKING, cx).into_any_element()
            }
            SheetBody::Failed(error) => h_flex()
                .gap_2()
                .items_center()
                .justify_between()
                .child(Self::warning("delete-sheet-failed", error, cx))
                .child(
                    app_button("delete-sheet-try-again", ButtonRole::Neutral)
                        .small()
                        .label(TRY_AGAIN)
                        .claim_activation_keys(true)
                        .loading(sheet.busy())
                        .on_click(on(&self.route, ResourceRoute::check_delete_sheet_again)),
                )
                .into_any_element(),
            SheetBody::Ready {
                sentence,
                member_lines,
                blocking,
                folders,
            } => {
                let open = sheet.folders_open();
                let toggle = self.sheet.downgrade();
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .id("delete-sheet-sentence")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(SharedString::from(sentence.clone()))
                            .text_sm()
                            .child(sentence),
                    )
                    .children(member_lines.into_iter().enumerate().map(|(index, line)| {
                        Self::warning(("delete-sheet-member", index), line, cx)
                    }))
                    .when_some(sheet.unreported().map(str::to_owned), |this, line| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(line),
                        )
                    })
                    .when(!blocking.is_empty(), |this| {
                        this.child(Self::folder_list(
                            "delete-sheet-blocking",
                            &blocking,
                            true,
                            cx,
                        ))
                    })
                    .when(folders.len() == 1, |this| {
                        this.child(Self::folder_list(
                            "delete-sheet-folders",
                            &folders,
                            false,
                            cx,
                        ))
                    })
                    .when(folders.len() > 1, |this| {
                        this.child(
                            v_flex()
                                .gap_2()
                                .child(disclosure(
                                    "delete-sheet-show-folders",
                                    show_folders(folders.len()),
                                    open,
                                    move |_, _, cx| {
                                        let _ = toggle.update(cx, |sheet, cx| {
                                            sheet.toggle_folders();
                                            cx.notify();
                                        });
                                    },
                                    cx,
                                ))
                                .when(open, |this| {
                                    this.child(Self::folder_list(
                                        "delete-sheet-folders",
                                        &folders,
                                        false,
                                        cx,
                                    ))
                                }),
                        )
                    })
                    .into_any_element()
            }
        };
        v_flex()
            .id("delete-sheet")
            .w_full()
            .gap_3()
            .when(changed, |this| {
                this.child(Self::warning(
                    "delete-sheet-changed",
                    CHANGED_SINCE_OPENED.to_owned(),
                    cx,
                ))
            })
            .child(content)
            .into_any_element()
    }

    fn render_footer(&self, cx: &App) -> AnyElement {
        let sheet = self.sheet.read(cx);
        let busy = sheet.busy();
        let action = match sheet.action() {
            SheetAction::Delete { label, enabled } => {
                app_button("delete-sheet-delete", ButtonRole::Destructive)
                    .label(label)
                    .loading(busy)
                    .disabled(!enabled || busy)
                    .on_click(on(&self.route, ResourceRoute::confirm_delete_sheet))
            }
            SheetAction::CheckAgain => app_button("delete-sheet-check-again", ButtonRole::Primary)
                .label(CHECK_AGAIN)
                .claim_activation_keys(true)
                .loading(busy)
                .disabled(busy)
                .on_click(on(&self.route, ResourceRoute::check_delete_sheet_again)),
        };
        h_flex()
            .id("delete-sheet-footer")
            .w_full()
            .justify_end()
            .gap_2()
            .child(
                app_button("delete-sheet-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .claim_activation_keys(true)
                    .track_focus(&self.cancel)
                    .on_click(on(&self.route, ResourceRoute::close_delete_sheet)),
            )
            .child(action)
            .into_any_element()
    }
}

impl Render for DeleteSheetView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.part {
            Part::Body => self.render_body(cx),
            Part::Footer => self.render_footer(cx),
        }
    }
}
