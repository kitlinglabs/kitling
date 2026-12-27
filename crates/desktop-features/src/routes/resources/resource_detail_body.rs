//! The detail pane's body: the summary (one banner, the facts, and the description),
//! then, under an "Instructions" label, either the rendered preview or, while Edit is on, the raw
//! source editor.

use super::description::{ResourceDescriptionSnapshot, render_resource_description, section_label};
use super::facts::{
    FactsStrip, render_damaged_banner, render_follow_banner, render_request_banner,
    render_update_check_banner,
};
use super::{ResourceDetailEvent, emit_on_click};
use crate::routes::resources::resource_inspector::{ResourceContentKind, ResourceInspectorView};
use crate::routes::resources::resource_presenters::{
    FollowBanner, RESOURCE_CONTENT_PARAGRAPH_GAP_REM, RESOURCE_CONTENT_VERTICAL_PADDING_PX,
    RESOURCE_DETAIL_READER_MAX_WIDTH, resource_markdown, resource_text_style,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::document_accessibility::document_accessibility;
use domain::identifiers::ResourceId;
use gpui::{
    AnyElement, App, Div, Entity, ListState, Role, SharedString, Window, div, prelude::*, px, rems,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Sizable as _, h_flex,
    input::{Textarea, TextareaState},
    scroll::ScrollableElement as _,
    text::{TextViewState, TextViewStyle},
    v_flex,
};

#[derive(Clone)]
pub(super) struct DetailSummary {
    /// The Resource's files are damaged. It comes before the others: they change nothing until
    /// the files are restored.
    pub(super) files_damaged: bool,
    /// What waits for the user's yes on this Resource. Shown before, and instead of, the
    /// follow banner: one banner at a time.
    pub(super) request_banner: Option<crate::routes::library::request_presenters::RequestBanner>,
    pub(super) follow_banner: Option<FollowBanner>,
    /// The skill's update waits on its eval check: what the check does or found, shown instead
    /// of the follow banner.
    pub(super) check_banner: Option<crate::routes::evals::waiting_update::UpdateCheckBanner>,
    pub(super) facts: FactsStrip,
    pub(super) description: ResourceDescriptionSnapshot,
}

impl DetailSummary {
    fn render(self, cx: &App) -> Vec<AnyElement> {
        let view = &self.facts.view;
        let banner = match (self.request_banner, self.check_banner, self.follow_banner) {
            _ if self.files_damaged => Some(render_damaged_banner(view)),
            (Some(request), _, _) => Some(render_request_banner(request, view, cx)),
            (None, Some(check), _) => Some(render_update_check_banner(check, view)),
            (None, None, follow) => follow.map(|banner| render_follow_banner(banner, view, cx)),
        };
        banner
            .into_iter()
            .chain([
                self.facts.into_any_element(),
                // The band's inner hairline: the facts above, when agents use it below.
                div()
                    .h(px(1.))
                    .w_full()
                    .bg(cx.theme().border)
                    .into_any_element(),
                render_resource_description(self.description, cx),
            ])
            .collect()
    }
}

const BODY_LABEL: &str = "Instructions";

fn body_label(cx: &App) -> impl IntoElement {
    section_label("resource-body-label", BODY_LABEL, cx)
}

/// The frontmatter band: the summary on a tinted surface, full-bleed, with a hairline below
/// that separates it from the open document canvas.
pub(crate) fn frontmatter_band(
    resource_name: &SharedString,
    cx: &App,
) -> gpui_base::ObservedElement<gpui::Stateful<Div>> {
    div()
        .id("resource-detail-summary")
        .test_support()
        .role(Role::Group)
        .aria_label(format!("Summary for {resource_name}"))
        .flex()
        .flex_col()
        .w_full()
        .flex_shrink_0()
        .pt(px(FRONTMATTER_PADDING_TOP_PX))
        .pb(px(FRONTMATTER_PADDING_BOTTOM_PX))
        .bg(cx.theme().sidebar)
        .border_b_1()
        .border_color(cx.theme().border)
}

const FRONTMATTER_PADDING_TOP_PX: f32 = 14.;
const FRONTMATTER_PADDING_BOTTOM_PX: f32 = 15.;
/// The canvas's space above the Instructions label.
const CANVAS_PADDING_TOP_PX: f32 = 18.;

/// The details' one column, which the header, the rows under it, the summary, and the body all
/// sit in, so they share a left edge and a right edge. Compact, the pane is the window, so the
/// column fills it; otherwise it starts from the left and stops at a reading width.
pub(crate) fn reader_column(compact: bool) -> Div {
    div()
        .w_full()
        .when(!compact, |column| {
            column
                .max_w(px(RESOURCE_DETAIL_READER_MAX_WIDTH))
                .self_start()
        })
        .px(px(desktop_ui::tokens::PAGE_GUTTER))
}

#[derive(IntoElement)]
pub(super) struct SourceBody {
    pub(super) resource_id: ResourceId,
    pub(super) resource_name: SharedString,
    pub(super) summary: DetailSummary,
    pub(super) compact: bool,
    pub(super) inspector: Entity<ResourceInspectorView>,
}

impl RenderOnce for SourceBody {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (body_scroll, content_kind, content) = {
            let inspector = self.inspector.read(cx);
            (
                inspector.body_scroll().clone(),
                inspector.content_kind(),
                inspector.content().clone(),
            )
        };
        v_flex()
            .id(format!("resource-detail-body-{}", self.resource_id))
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&body_scroll)
            .child(
                frontmatter_band(&self.resource_name, cx).child(
                    reader_column(self.compact)
                        .flex()
                        .flex_col()
                        .gap_3()
                        .children(self.summary.render(cx)),
                ),
            )
            .child(Overview {
                resource_name: self.resource_name,
                content_kind,
                content,
                compact: self.compact,
            })
            .vertical_scrollbar(&body_scroll)
    }
}

#[derive(IntoElement)]
struct Overview {
    resource_name: SharedString,
    content_kind: ResourceContentKind,
    content: Entity<TextareaState>,
    compact: bool,
}

impl RenderOnce for Overview {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            resource_name,
            content_kind,
            content,
            compact,
        } = self;
        div()
            .id("resource-overview")
            .role(Role::Document)
            .aria_label(format!("{BODY_LABEL} for {resource_name}"))
            .flex()
            .flex_col()
            .w_full()
            .flex_shrink_0()
            .child(
                div()
                    .id("resource-content-body")
                    .role(Role::Group)
                    .aria_label(format!(
                        "{} content for {resource_name}",
                        content_kind.label()
                    ))
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(
                        reader_column(compact)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .pt(px(CANVAS_PADDING_TOP_PX))
                            .pb(px(RESOURCE_CONTENT_VERTICAL_PADDING_PX))
                            .child(body_label(cx))
                            .child(
                                // Bordered at rest like the description field above it; the
                                // monospace font says it is Markdown source.
                                div()
                                    .id("resource-content-source-editor")
                                    .debug_selector(|| "resource-content-source-editor".to_owned())
                                    .w_full()
                                    .child(
                                        Textarea::new(&content)
                                            .aria_label(format!(
                                                "Raw {} source",
                                                content_kind.label()
                                            ))
                                            .appearance(true)
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .w_full(),
                                    ),
                            ),
                    ),
            )
    }
}

#[derive(IntoElement)]
pub(super) struct PreviewBody {
    pub(super) resource_id: ResourceId,
    pub(super) resource_name: SharedString,
    pub(super) summary: DetailSummary,
    pub(super) compact: bool,
    pub(super) duplicate_title: bool,
    pub(super) inspector: Entity<ResourceInspectorView>,
}

impl RenderOnce for PreviewBody {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (preview_scroll, content_text, content_for_accessibility) = {
            let inspector = self.inspector.read(cx);
            (
                inspector.preview_scroll(),
                inspector.content_text().clone(),
                inspector.rendered_preview(),
            )
        };
        let list = PreviewItems {
            resource_name: self.resource_name,
            summary: self.summary,
            compact: self.compact,
            duplicate_title: self.duplicate_title,
            content_text,
            text_style: resource_text_style(cx),
        }
        .into_list(preview_scroll.clone());

        div()
            .id(format!("resource-detail-body-{}", self.resource_id))
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .id(format!(
                        "resource-content-preview-canvas-{}",
                        self.resource_id
                    ))
                    .role(Role::Document)
                    .aria_label(BODY_LABEL)
                    .a11y_synthetic_children(move |builder| {
                        document_accessibility(builder, &content_for_accessibility);
                    })
                    .size_full()
                    .child(
                        div()
                            .size_full()
                            .child(list)
                            .vertical_scrollbar(&preview_scroll),
                    ),
            )
    }
}

struct PreviewItems {
    resource_name: SharedString,
    summary: DetailSummary,
    compact: bool,
    duplicate_title: bool,
    content_text: Entity<TextViewState>,
    text_style: TextViewStyle,
}

impl PreviewItems {
    fn into_list(self, state: ListState) -> gpui::List {
        gpui::list(state, move |ix, _window, cx| match ix {
            0 => self.summary_item(cx),
            1 => self.label_item(cx),
            2 => self.content_item(),
            _ => self.bounded_note(cx),
        })
        .size_full()
    }

    fn summary_item(&self, cx: &App) -> AnyElement {
        let summary = v_flex()
            .w_full()
            .gap_3()
            .children(self.summary.clone().render(cx));
        frontmatter_band(&self.resource_name, cx)
            .child(reader_column(self.compact).child(summary))
            .into_any_element()
    }

    fn label_item(&self, cx: &App) -> AnyElement {
        let hint = self.duplicate_title.then(|| {
            h_flex()
                .id("resource-duplicate-title")
                .test_support()
                .role(Role::Group)
                .aria_label("Title appears twice")
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Title appears twice")
                .child(
                    app_button("resource-remove-duplicate-title", ButtonRole::Neutral)
                        .label("Remove one")
                        .xsmall()
                        .on_click(emit_on_click(
                            self.summary.facts.view.clone(),
                            ResourceDetailEvent::RemoveDuplicateTitle,
                        )),
                )
        });
        div()
            .w_full()
            .flex_shrink_0()
            .pt(px(CANVAS_PADDING_TOP_PX))
            .pb_1()
            .child(
                reader_column(self.compact)
                    .child(h_flex().gap_3().child(body_label(cx)).children(hint)),
            )
            .into_any_element()
    }

    fn content_item(&self) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .w_full()
            .flex_shrink_0()
            .pb(rems(RESOURCE_CONTENT_PARAGRAPH_GAP_REM))
            .child(
                reader_column(self.compact)
                    .debug_selector(|| "resource-content-preview".to_owned())
                    .child(resource_markdown(
                        &self.content_text,
                        self.text_style.clone(),
                    )),
            )
            .into_any_element()
    }

    fn bounded_note(&self, cx: &App) -> AnyElement {
        div()
            .flex_shrink_0()
            .w_full()
            .pb(px(RESOURCE_CONTENT_VERTICAL_PADDING_PX))
            .child(
                reader_column(self.compact)
                    .mt_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("The content preview is bounded to keep the inspector responsive."),
            )
            .into_any_element()
    }
}
