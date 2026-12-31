//! Review on "Codex has a different version": what the harness's copy says instead of the
//! Library's version, when each was last changed, and the choice between using either everywhere
//! and keeping both.

use super::resource_presenters::{
    KEEP_BOTH, USE_LIBRARY_VERSION, VersionSide, copy_harnesses, harness_list, newer_side,
    taken_copy_keep_mutations, taken_copy_replace_mutation, taken_copy_use_mutation,
    use_harness_version, version_dates,
};
use super::resource_route::ResourceRoute;
use super::version_history_view::{DiffListing, DiffRows, render_all_changes};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::shell::native_sheet::{NativeSheetSpec, open_native_sheet_with};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use engine::mutations::LibraryMutation;
use engine::read_models::ResourceDetail;
use gpui::{
    AnyWindowHandle, App, Context, Entity, IntoElement, Render, Role, SharedString, WeakEntity,
    Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, StyledExt as _, h_flex, spinner::Spinner, v_flex};

const KEPT_IN_HISTORY: &str = "Whichever you use, the other stays in Version history.";
const COMPARING: &str = "Comparing the two versions";
const COMPARE_FAILED: &str = "Couldn’t compare the two versions. Close this and try again.";

enum Comparison {
    Loading,
    Ready(DiffListing),
    Failed,
}

struct TakenCopyReview {
    harnesses: SharedString,
    /// When the Library's version and the harness's were last changed.
    dates: [Option<SharedString>; 2],
    comparison: Comparison,
}

/// What the review offers to do, and the side that is clearly newer.
struct Choices {
    keep: Vec<LibraryMutation>,
    replace: LibraryMutation,
    take: Option<(SharedString, LibraryMutation)>,
    newer: Option<VersionSide>,
}

impl Choices {
    fn render(
        &self,
        page: &WeakEntity<ResourceRoute>,
        parent: AnyWindowHandle,
    ) -> impl IntoElement {
        // Neither side leads unless it is clearly the newer one.
        let role = |side| {
            if self.newer == Some(side) {
                ButtonRole::Primary
            } else {
                ButtonRole::Neutral
            }
        };
        h_flex()
            .w_full()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .child(choice(
                (
                    "taken-copy-keep-both",
                    KEEP_BOTH.into(),
                    ButtonRole::Neutral,
                ),
                self.keep.clone(),
                page.clone(),
                parent,
            ))
            .child(choice(
                (
                    "taken-copy-use-library",
                    USE_LIBRARY_VERSION.into(),
                    role(VersionSide::Library),
                ),
                vec![self.replace.clone()],
                page.clone(),
                parent,
            ))
            .children(self.take.clone().map(|(label, take)| {
                choice(
                    ("taken-copy-use-harness", label, role(VersionSide::Harness)),
                    vec![take],
                    page.clone(),
                    parent,
                )
            }))
    }
}

/// Opens the review of the taken copy line at `index`. Nothing happens when the line is gone.
pub(super) fn open_taken_copy_review(
    detail: &ResourceDetail,
    index: usize,
    library: &Entity<LibrarySessionController>,
    window: &Window,
    cx: &mut Context<ResourceRoute>,
) {
    let Some(copy) = detail.taken_copies.get(index) else {
        return;
    };
    let (Some(replace), Some(target_id)) = (
        taken_copy_replace_mutation(detail, index),
        copy.target_ids.first().cloned(),
    ) else {
        return;
    };
    let head_origin = detail.head_origin.as_ref();
    let newer = copy
        .version
        .as_ref()
        .and_then(|version| newer_side(version, head_origin));
    let dates = copy.version.as_ref().map_or([None, None], |version| {
        version_dates(
            version,
            head_origin,
            crate::features::relative_time::local_now(cx),
        )
        .map(|date| date.map(SharedString::from))
    });
    let harnesses = SharedString::from(harness_list(&copy_harnesses(detail, copy)));
    let choices = Choices {
        keep: taken_copy_keep_mutations(detail, index),
        replace,
        take: taken_copy_use_mutation(detail, index)
            .map(|take| (use_harness_version(&harnesses).into(), take)),
        newer,
    };
    let resource_id = detail.resource.id.clone();
    let title = SharedString::from(format!(
        "“{}” is different in {harnesses}",
        domain::trust::visible_text(&detail.resource.name)
    ));
    let library = library.clone();
    let page = cx.entity().downgrade();
    let parent = window.window_handle();
    let spec =
        NativeSheetSpec::without_body(move |_| title.clone(), gpui::size(px(640.), px(520.)))
            .id("taken-copy-review")
            .footer(move |_, _| choices.render(&page, parent).into_any_element());
    let _ = open_native_sheet_with(window, cx, spec, move |spec, _, cx| {
        let read = library
            .read(cx)
            .request_handle(cx)
            .map(|handle| handle.read_taken_copy_changes(resource_id, target_id, cx));
        let review = cx.new(|cx| {
            let mut review = TakenCopyReview {
                harnesses,
                dates,
                comparison: Comparison::Failed,
            };
            if let Some(read) = read {
                review.comparison = Comparison::Loading;
                cx.spawn(async move |this: WeakEntity<TakenCopyReview>, cx| {
                    let comparison = match read.await {
                        Ok(changes) => {
                            let rows = cx
                                .background_executor()
                                .spawn(async move { DiffRows::build(&changes, &[]) })
                                .await;
                            Comparison::Ready(DiffListing::new(rows))
                        }
                        Err(error) => {
                            tracing::warn!(?error, "could not compare a harness's copy");
                            Comparison::Failed
                        }
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.comparison = comparison;
                        cx.notify();
                    });
                })
                .detach();
            }
            review
        });
        (spec.body_view(review), ())
    });
}

fn choice(
    (id, label, role): (&'static str, SharedString, ButtonRole),
    mutations: Vec<LibraryMutation>,
    page: WeakEntity<ResourceRoute>,
    parent: AnyWindowHandle,
) -> impl IntoElement {
    app_button(id, role)
        .label(label)
        .on_click(move |_, sheet, cx| {
            sheet.remove_window();
            let (mutations, page) = (mutations.clone(), page.clone());
            let _ = parent.update(cx, move |_, window, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.submit_target_choices(mutations, window, cx);
                });
            });
        })
}

impl TakenCopyReview {
    /// Which side each mark is, since the changed lines carry only "−" and "+".
    fn render_legend(&self, cx: &App) -> impl IntoElement {
        let [library_date, harness_date] = self.dates.clone();
        let side = |id: &'static str, text: SharedString, color, date: Option<SharedString>| {
            h_flex()
                .flex_wrap()
                .gap_x_2()
                .text_sm()
                .child(
                    div()
                        .id(id)
                        .test_support()
                        .role(Role::Label)
                        .aria_label(text.clone())
                        .font_medium()
                        .text_color(color)
                        .child(text),
                )
                .children(date.map(|date| {
                    div()
                        .id((id, 1usize))
                        .test_support()
                        .role(Role::Label)
                        .aria_label(date.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(date)
                }))
        };
        h_flex()
            .flex_wrap()
            .gap_x_4()
            .gap_y_1()
            .child(side(
                "taken-copy-legend-library",
                "− Your Library".into(),
                cx.theme().danger,
                library_date,
            ))
            .child(side(
                "taken-copy-legend-harness",
                format!("+ {}", self.harnesses).into(),
                cx.theme().success,
                harness_date,
            ))
    }
}

impl Render for TakenCopyReview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = |text: &'static str| {
            div()
                .id("taken-copy-status")
                .test_support()
                .role(Role::Status)
                .aria_label(text)
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(KEPT_IN_HISTORY),
            )
            .map(|this| match &self.comparison {
                Comparison::Loading => this.child(
                    h_flex()
                        .gap_2()
                        .child(Spinner::new().color(cx.theme().muted_foreground))
                        .child(status(COMPARING)),
                ),
                Comparison::Failed => this.child(status(COMPARE_FAILED)),
                Comparison::Ready(listing) => this
                    .child(self.render_legend(cx))
                    .child(render_all_changes(listing)),
            })
    }
}
