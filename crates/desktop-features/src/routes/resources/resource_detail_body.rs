//! The detail pane's body: the summary (one banner, the facts, and the description),
//! then, under an "Instructions" label, either the rendered preview or, while Edit is on, the raw
//! source editor. While an earlier version is previewed, its bar leads the summary and its own
//! content, read-only, takes the preview's place.

use super::description::{ResourceDescriptionSnapshot, render_resource_description, section_label};
use super::facts::{
    FactsStrip, render_follow_banner, render_request_banner, render_update_check_banner,
};
use super::{ResourceDetailEvent, ResourceDetailView, emit_on_click};
use crate::routes::resources::resource_inspector::{ResourceContentKind, ResourceInspectorView};
use crate::routes::resources::resource_presenters::{
    DeliveryException, FollowBanner, InstallationFact, PermissionsFact,
    RESOURCE_CONTENT_PARAGRAPH_GAP_REM, RESOURCE_CONTENT_VERTICAL_PADDING_PX,
    RESOURCE_DETAIL_READER_MAX_WIDTH, resource_markdown, resource_text_style,
};
use crate::routes::resources::version_picker::{
    BACK_TO_CURRENT, PREVIEW_LOAD_FAILED, PickerVersion, PreviewContent, PreviewRestore, RESTORE,
    SHOW_IN_HISTORY, VersionPickerFact, preview_body, preview_title,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button, toolbar_button};
use desktop_ui::primitives::document_accessibility::document_accessibility;
use desktop_ui::primitives::feedback::busy_indicator;
use desktop_ui::primitives::notice::Notice;
use desktop_ui::primitives::status::{Tone, status_line};
use domain::{harness::HarnessId, identifiers::ResourceId, resource::ResourceKind};
use gpui::{
    AnyElement, App, Div, Entity, ListState, Role, ScrollHandle, SharedString, WeakEntity, Window,
    div, prelude::*, px, rems,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex,
    input::{Textarea, TextareaState},
    scroll::ScrollableElement as _,
    text::{TextViewState, TextViewStyle},
    v_flex,
};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct DetailSummary {
    pub(super) kind: ResourceKind,
    pub(super) show_type: bool,
    pub(super) harnesses: Arc<[HarnessId]>,
    /// What waits for the user's yes on this Resource. Shown before, and instead of, the
    /// follow banner: one banner at a time.
    pub(super) request_banner: Option<crate::routes::library::request_presenters::RequestBanner>,
    pub(super) follow_banner: Option<FollowBanner>,
    /// The skill's update waits on its eval check: what the check does or found, shown instead
    /// of the follow banner.
    pub(super) check_banner: Option<crate::routes::evals::waiting_update::UpdateCheckBanner>,
    pub(super) invocation: Option<SharedString>,
    pub(super) versions: Option<String>,
    /// With two or more versions, the Versions fact is a picker instead.
    pub(super) version_picker: Option<VersionPickerFact>,
    pub(super) tags: Arc<[String]>,
    pub(super) tag_picker: super::facts::DetailTagPicker,
    pub(super) publications: Vec<super::facts::PublicationRow>,
    pub(super) facts: Arc<[InstallationFact]>,
    pub(super) source_line: Option<crate::routes::discover::sources::source_presenters::SourceLine>,
    pub(super) permissions: Option<PermissionsFact>,
    /// Unapproved permissions cannot be read or left out, so nothing is sent until approved.
    pub(super) permissions_unreadable: bool,
    pub(super) off_line: Option<super::facts::OffLine>,
    pub(super) excluded_targets: Arc<[String]>,
    pub(super) plugin_lines: Vec<crate::routes::resources::resource_presenters::PluginLine>,
    pub(super) taken_files: Arc<[SharedString]>,
    pub(super) taken_copies: super::facts::TakenCopies,
    pub(super) override_files: Arc<[SharedString]>,
    pub(super) exception: Option<DeliveryException>,
    pub(super) view: WeakEntity<ResourceDetailView>,
    pub(super) library_says_no_harness: bool,
    pub(super) description: ResourceDescriptionSnapshot,
}

impl DetailSummary {
    fn render(self, inspector: Entity<ResourceInspectorView>, cx: &App) -> Vec<AnyElement> {
        let banner = match (self.request_banner, self.check_banner, self.follow_banner) {
            (Some(request), _, _) => Some(render_request_banner(request, &self.view, cx)),
            (None, Some(check), _) => Some(render_update_check_banner(check, &self.view)),
            (None, None, follow) => {
                follow.map(|banner| render_follow_banner(banner, &self.view, cx))
            }
        };
        banner
            .into_iter()
            .chain([
                FactsStrip {
                    kind: self.kind,
                    show_type: self.show_type,
                    harnesses: self.harnesses,
                    invocation: self.invocation,
                    versions: self.versions,
                    version_picker: self.version_picker,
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

/// The details while an earlier version is previewed: the bar saying which and what agents get
/// meanwhile, with Show in history, Back to current, and Restore; the summary with that
/// version's description; then its content, read-only.
#[derive(IntoElement)]
pub(super) struct VersionPreviewBody {
    pub(super) resource_id: ResourceId,
    pub(super) resource_name: SharedString,
    pub(super) summary: DetailSummary,
    pub(super) compact: bool,
    pub(super) inspector: Entity<ResourceInspectorView>,
    pub(super) version: PickerVersion,
    /// The number of the version in use, when known.
    pub(super) current: Option<usize>,
    pub(super) content: PreviewContent,
    pub(super) restore: PreviewRestore,
    pub(super) scroll: ScrollHandle,
}

impl RenderOnce for VersionPreviewBody {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let view = self.summary.view.clone();
        let bar = preview_bar(&self.version, self.current, &self.restore, &view, cx);
        let content = match self.content {
            PreviewContent::Loading => busy_indicator(
                "resource-version-preview-loading",
                "Loading this version",
                gpui_component::spinner::Spinner::new().small(),
            )
            .into_any_element(),
            PreviewContent::Loaded(state) => div()
                .debug_selector(|| "resource-version-preview-content".to_owned())
                .child(resource_markdown(&state, resource_text_style(cx)))
                .into_any_element(),
            PreviewContent::Failed => v_flex()
                .gap_2()
                .items_start()
                .child(status_line(
                    "resource-version-preview-failed",
                    PREVIEW_LOAD_FAILED,
                    Tone::Error,
                    IconName::CircleX,
                    cx,
                ))
                .child(
                    app_button("resource-version-preview-failed-back", ButtonRole::Neutral)
                        .label(BACK_TO_CURRENT)
                        .on_click(leave_preview(view)),
                )
                .into_any_element(),
        };
        v_flex()
            .id(format!("resource-detail-body-{}", self.resource_id))
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                frontmatter_band(&self.resource_name, cx).child(
                    reader_column(self.compact)
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(bar)
                        .children(self.summary.render(self.inspector, cx)),
                ),
            )
            .child(
                div()
                    .id("resource-version-preview")
                    .test_support()
                    .role(Role::Document)
                    .aria_label(format!("{BODY_LABEL} in {}", self.version.short_label()))
                    .w_full()
                    .flex_shrink_0()
                    .child(
                        reader_column(self.compact)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .pt(px(CANVAS_PADDING_TOP_PX))
                            .pb(px(RESOURCE_CONTENT_VERTICAL_PADDING_PX))
                            .child(body_label(cx))
                            .child(content),
                    ),
            )
            .vertical_scrollbar(&self.scroll)
    }
}

/// Back to current: the bar and its button go, so focus moves to the heading instead of being
/// lost with them.
fn leave_preview(
    view: WeakEntity<ResourceDetailView>,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.heading_focus.focus(window, cx);
            cx.emit(ResourceDetailEvent::LeaveVersionPreview);
        });
    }
}

/// "Viewing version 3 · Dec 12, 09:41" and what agents get meanwhile, then its buttons on their
/// own row at the end: Show in history, Back to current, and Restore, the page's primary.
fn preview_bar(
    version: &PickerVersion,
    current: Option<usize>,
    restore: &PreviewRestore,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    let pending = *restore == PreviewRestore::Pending;
    let failed = match restore {
        PreviewRestore::Failed(message) => Some(message.clone()),
        PreviewRestore::Idle | PreviewRestore::Pending => None,
    };
    // Unnumbered, the version in use is named "the current version" too.
    let current = version.number.and(current);
    Notice::new("resource-version-preview-bar", preview_title(version))
        .body(preview_body(current))
        .flex_col()
        .items_stretch()
        .gap_2()
        .action(
            v_flex()
                .w_full()
                .gap_2()
                .when_some(failed, |this, message| {
                    this.child(status_line(
                        "resource-version-preview-restore-failed",
                        message,
                        Tone::Error,
                        IconName::CircleX,
                        cx,
                    ))
                })
                .child(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            toolbar_button("resource-version-preview-show-in-history", cx)
                                .label(SHOW_IN_HISTORY)
                                .on_click(emit_on_click(
                                    view.clone(),
                                    ResourceDetailEvent::ShowPreviewInHistory,
                                )),
                        )
                        .child(
                            app_button("resource-version-preview-back", ButtonRole::Neutral)
                                .label(BACK_TO_CURRENT)
                                .disabled(pending)
                                .on_click(leave_preview(view.clone())),
                        )
                        .child(
                            app_button("resource-version-preview-restore", ButtonRole::Primary)
                                .label(RESTORE)
                                .loading(pending)
                                .disabled(pending)
                                .on_click(emit_on_click(
                                    view.clone(),
                                    ResourceDetailEvent::RestorePreviewedVersion,
                                )),
                        ),
                ),
        )
        .into_any_element()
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

    fn summary_item(&self, cx: &App) -> AnyElement {
        let summary = v_flex()
            .w_full()
            .gap_3()
            .children(self.summary.clone().render(self.inspector.clone(), cx));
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
                            self.summary.view.clone(),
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
