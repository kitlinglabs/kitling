//! The detail pane's body: the summary (one banner, the facts, and the description),
//! then, under an "Instructions" label, either the rendered preview or, while Edit is on, the raw
//! source editor.

use super::description::{ResourceDescriptionSnapshot, render_resource_description, section_label};
use super::facts::{
    FactsStrip, render_follow_banner, render_request_banner, render_update_check_banner,
};
use super::{ResourceDetailEvent, ResourceDetailView, emit_on_click};
use crate::routes::resources::resource_inspector::{ResourceContentKind, ResourceInspectorView};
use crate::routes::resources::resource_presenters::{
    DeliveryException, FollowBanner, InstallationFact, PermissionsFact,
    RESOURCE_CONTENT_HORIZONTAL_PADDING_PX, RESOURCE_CONTENT_PARAGRAPH_GAP_REM,
    RESOURCE_CONTENT_VERTICAL_PADDING_PX, RESOURCE_DETAIL_READER_MAX_WIDTH, resource_markdown,
    resource_text_style,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::document_accessibility::document_accessibility;
use domain::identifiers::ResourceId;
use gpui::{
    AnyElement, App, Div, Entity, ListState, Role, SharedString, WeakEntity, Window, div,
    prelude::*, px, rems,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Sizable as _, h_flex,
    input::{Textarea, TextareaState},
    scroll::ScrollableElement as _,
    text::{TextViewState, TextViewStyle},
    v_flex,
};
use std::sync::Arc;

/// What the summary above the content shows.
#[derive(Clone)]
pub(super) struct DetailSummary {
    /// What waits for the user's yes on this Resource. Shown before, and instead of, the
    /// follow banner: one banner at a time.
    pub(super) request_banner: Option<crate::routes::library::request_presenters::RequestBanner>,
    /// Why the source's updates wait, with the way on; at most one.
    pub(super) follow_banner: Option<FollowBanner>,
    /// The skill's update waits on its eval check: what the check does or found, shown instead
    /// of the follow banner.
    pub(super) check_banner: Option<crate::routes::evals::waiting_update::UpdateCheckBanner>,
    /// How Claude Code invokes this Resource (`/<plugin>:<slug>` or `<plugin>:<slug>`).
    pub(super) invocation: Option<SharedString>,
    /// "3 versions · changed 2m ago", once read.
    pub(super) versions: Option<String>,
    /// Calm saved-copy notes under Versions, one per harness with a backup parented on head.
    pub(super) saved_copies:
        Arc<[crate::routes::resources::resource_presenters::SavedCopyNoteLine]>,
    /// The Resource's tags, as chips that open each tag's page, then Add tag.
    pub(super) tags: Arc<[String]>,
    /// State for the inline tag picker alongside the tag chips.
    pub(super) tag_picker: super::facts::DetailTagPicker,
    /// The marketplaces the Skill was added to, one row each, under Versions.
    pub(super) publications: Vec<super::facts::PublicationRow>,
    pub(super) facts: Arc<[InstallationFact]>,
    /// The source the Resource follows, as one status line (S4a).
    pub(super) source_line: Option<crate::routes::library::source_presenters::SourceLine>,
    /// It was installed without the tool permissions it asks for, so Allow is offered.
    pub(super) permissions: Option<PermissionsFact>,
    /// Unapproved permissions cannot be read or left out, so nothing is sent until approved.
    pub(super) permissions_unreadable: bool,
    /// The Resource is off: the facts lead with the Off line and its Turn on.
    pub(super) off_line: Option<super::facts::OffLine>,
    /// Labels of the Targets deselected at install, in the detail's order.
    pub(super) excluded_targets: Arc<[String]>,
    /// Targets an enabled harness plugin provides (S4b); those with something to say get a line.
    pub(super) plugin_lines: Vec<crate::routes::resources::resource_presenters::PluginLine>,
    /// Targets whose instruction file is taken, one line each.
    pub(super) taken_files: Arc<[SharedString]>,
    /// The user's own copies automatic delivery leaves alone, one line each.
    pub(super) taken_copies: super::facts::TakenCopies,
    /// Targets whose Harness reads an override file instead, one line each.
    pub(super) override_files: Arc<[SharedString]>,
    pub(super) exception: Option<DeliveryException>,
    pub(super) view: WeakEntity<ResourceDetailView>,
    /// The Library's line beside the details already says no AI harness gets anything, so the
    /// details do not say it of this Resource.
    pub(super) library_says_no_harness: bool,
    pub(super) description: ResourceDescriptionSnapshot,
}

impl DetailSummary {
    fn render(self, inspector: Entity<ResourceInspectorView>, cx: &App) -> Vec<AnyElement> {
        let banner = match (self.request_banner, self.check_banner, self.follow_banner) {
            (Some(request), _, _) => Some(render_request_banner(request, &self.view, cx)),
            (None, Some(check), _) => Some(render_update_check_banner(check, &self.view, cx)),
            (None, None, follow) => {
                follow.map(|banner| render_follow_banner(banner, &self.view, cx))
            }
        };
        banner
            .into_iter()
            .chain([
                FactsStrip {
                    invocation: self.invocation,
                    versions: self.versions,
                    saved_copies: self.saved_copies,
                    tags: self.tags,
                    tag_picker: self.tag_picker,
                    publications: self.publications,
                    facts: self.facts,
                    source_line: self.source_line,
                    permissions: self.permissions,
                    permissions_unreadable: self.permissions_unreadable,
                    off_line: self.off_line,
                    excluded_targets: self.excluded_targets,
                    plugin_lines: self.plugin_lines,
                    taken_files: self.taken_files,
                    taken_copies: self.taken_copies,
                    override_files: self.override_files,
                    exception: self.exception,
                    view: self.view,
                    library_says_no_harness: self.library_says_no_harness,
                    inspector,
                }
                .into_any_element(),
                render_resource_description(self.description, cx),
            ])
            .collect()
    }
}

/// Names the body, so it reads as separate from the description above it.
const BODY_LABEL: &str = "Instructions";

fn body_label(cx: &App) -> impl IntoElement {
    section_label("resource-body-label", BODY_LABEL, cx)
}

/// The details' one column, which the header, the rows under it, the summary, and the body all
/// sit in, so they share a left edge and a right edge. Compact, the pane is the window, so the
/// column fills it; otherwise it starts from the left and stops at a reading width.
pub(super) fn reader_column(compact: bool) -> Div {
    div()
        .w_full()
        .when(!compact, |column| {
            column
                .max_w(px(RESOURCE_DETAIL_READER_MAX_WIDTH))
                .self_start()
        })
        .px(px(RESOURCE_CONTENT_HORIZONTAL_PADDING_PX))
}

/// Editing: the summary and the raw source editor in one scrolling column.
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
                div()
                    .id("resource-detail-summary")
                    .role(Role::Group)
                    .aria_label(format!("Summary for {}", self.resource_name))
                    .flex()
                    .flex_col()
                    .w_full()
                    .flex_shrink_0()
                    .gap_3()
                    .pb_6()
                    .child(
                        reader_column(self.compact)
                            .flex()
                            .flex_col()
                            .gap_3()
                            .children(self.summary.render(self.inspector.clone(), cx)),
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

/// The raw source of the Resource, edited in place.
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

/// Reading: a virtual list of the summary, the "Instructions" label, the rendered content, and a note that
/// the preview is bounded.
#[derive(IntoElement)]
pub(super) struct PreviewBody {
    pub(super) resource_id: ResourceId,
    pub(super) resource_name: SharedString,
    pub(super) summary: DetailSummary,
    pub(super) compact: bool,
    /// The body opens with its title twice and a clean edit can remove one.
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
            inspector: self.inspector,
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

/// The preview list's rows, rendered on demand as the list scrolls.
struct PreviewItems {
    resource_name: SharedString,
    summary: DetailSummary,
    compact: bool,
    duplicate_title: bool,
    inspector: Entity<ResourceInspectorView>,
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

    /// The body strips the frontmatter, so the description is shown here: it is what an AI harness
    /// reads to decide whether to load the Resource.
    fn summary_item(&self, cx: &App) -> AnyElement {
        let summary = v_flex()
            .w_full()
            .gap_3()
            .children(self.summary.clone().render(self.inspector.clone(), cx));
        div()
            .id("resource-detail-summary")
            .role(Role::Group)
            .aria_label(format!("Summary for {}", self.resource_name))
            .flex()
            .flex_col()
            .w_full()
            .flex_shrink_0()
            .gap_3()
            .pb_6()
            .child(reader_column(self.compact).child(summary))
            .into_any_element()
    }

    /// The "Instructions" label, with "Title appears twice · Remove one" beside it when the body
    /// opens with its title twice.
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
                            self.summary.view.clone(),
                            ResourceDetailEvent::RemoveDuplicateTitle,
                        )),
                )
        });
        div()
            .w_full()
            .flex_shrink_0()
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
