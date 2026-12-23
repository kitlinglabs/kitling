//! Review on "Codex has a different version": what the harness's copy says instead of the
//! Library's version, and the choice between using the Library's there and keeping both.

use super::resource_presenters::{
    KEEP_BOTH, USE_LIBRARY_VERSION, copy_harnesses, harness_list, taken_copy_keep_mutations,
    taken_copy_replace_mutation,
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

const COMPARING: &str = "Comparing the two versions";
const COMPARE_FAILED: &str = "Couldn’t compare the two versions. Close this and try again.";

enum Comparison {
    Loading,
    Ready(DiffListing),
    Failed,
}

struct TakenCopyReview {
    harnesses: SharedString,
    comparison: Comparison,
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
    let keep = taken_copy_keep_mutations(detail, index);
    let harnesses = SharedString::from(harness_list(&copy_harnesses(detail, copy)));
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
            .footer(move |_, _| {
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(choice(
                        ("taken-copy-keep-both", KEEP_BOTH, ButtonRole::Neutral),
                        keep.clone(),
                        page.clone(),
                        parent,
                    ))
                    .child(choice(
                        (
                            "taken-copy-use-library",
                            USE_LIBRARY_VERSION,
                            ButtonRole::Primary,
                        ),
                        vec![replace.clone()],
                        page.clone(),
                        parent,
                    ))
                    .into_any_element()
            });
    let _ = open_native_sheet_with(window, cx, spec, move |spec, _, cx| {
        let read = library
            .read(cx)
            .request_handle(cx)
            .map(|handle| handle.read_taken_copy_changes(resource_id, target_id, cx));
        let review = cx.new(|cx| {
            let mut review = TakenCopyReview {
                harnesses,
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
    (id, label, role): (&'static str, &'static str, ButtonRole),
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
        let side = |id: &'static str, text: SharedString, color| {
            div()
                .id(id)
                .test_support()
                .role(Role::Label)
                .aria_label(text.clone())
                .text_sm()
                .font_medium()
                .text_color(color)
                .child(text)
        };
        h_flex()
            .gap_4()
            .child(side(
                "taken-copy-legend-library",
                "− Your Library".into(),
                cx.theme().danger,
            ))
            .child(side(
                "taken-copy-legend-harness",
                format!("+ {}", self.harnesses).into(),
                cx.theme().success,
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
                    .child(format!(
                        "Using your Library’s version replaces the copy in {}. The old copy stays \
                         in Version history.",
                        self.harnesses
                    )),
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
