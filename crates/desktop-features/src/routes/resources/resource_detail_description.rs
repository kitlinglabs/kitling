//! The detail pane's Resource description: read (a long one clamped to two lines behind Show
//! more), or, while Edit is on, a bordered field.

use crate::routes::resources::resource_inspector::ResourceInspectorView;
use crate::routes::resources::resource_presenters::{
    RESOURCE_CONTENT_BODY_FONT_SIZE_PX, RESOURCE_CONTENT_LINE_HEIGHT_PX,
};
use desktop_ui::primitives::button::disclosure_button;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::text_line;
use domain::resource::ResourceKind;
use gpui::{App, Entity, SharedString, WeakEntity, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _,
    input::{Textarea, TextareaState},
    v_flex,
};

/// Longer than this (about two lines at the pane's reading width), a description is clamped.
const CLAMP_AFTER_CHARS: usize = 135;
const CLAMPED_LINES: usize = 2;
const SHOW_MORE: &str = "Show more";
const SHOW_LESS: &str = "Show less";

const fn description_label(kind: ResourceKind) -> &'static str {
    match kind {
        ResourceKind::Skill | ResourceKind::Agent => "When agents use this",
        ResourceKind::Command | ResourceKind::Instruction => "Description",
    }
}

const fn empty_description(kind: ResourceKind) -> &'static str {
    match kind {
        ResourceKind::Skill | ResourceKind::Agent => {
            "No description. Edit to add one so agents know when to use this."
        }
        ResourceKind::Command | ResourceKind::Instruction => "No description. Edit to add one.",
    }
}

#[derive(Clone)]
pub(super) struct ResourceDescriptionSnapshot {
    input: Entity<TextareaState>,
    value: SharedString,
    editing: bool,
    kind: ResourceKind,
    /// Show more is on for this Resource.
    expanded: bool,
    view: WeakEntity<super::ResourceDetailView>,
}

impl ResourceDescriptionSnapshot {
    pub(super) fn capture(
        inspector: &Entity<ResourceInspectorView>,
        kind: ResourceKind,
        expanded: bool,
        view: WeakEntity<super::ResourceDetailView>,
        cx: &App,
    ) -> Self {
        let inspector = inspector.read(cx);
        let input = inspector.description().clone();
        Self {
            value: input.read(cx).value(),
            input,
            editing: inspector.editing(),
            kind,
            expanded,
            view,
        }
    }

    /// The description of a previewed version, read-only, in place of the one in use.
    pub(super) fn previewing(self, description: &str) -> Self {
        Self {
            value: description.to_owned().into(),
            editing: false,
            ..self
        }
    }
}

/// A detail section's label, a level 3 heading under the Resource's name.
pub(super) fn section_label(id: &'static str, text: &'static str, cx: &App) -> impl IntoElement {
    heading(id, text, 3)
        .debug_selector(move || id.to_owned())
        .text_xs()
        .text_color(cx.theme().muted_foreground)
}

fn label(kind: ResourceKind, cx: &App) -> impl IntoElement {
    section_label("resource-description-label", description_label(kind), cx)
}

fn render_reading(snapshot: ResourceDescriptionSnapshot, cx: &App) -> gpui::AnyElement {
    let ResourceDescriptionSnapshot {
        value,
        kind,
        expanded,
        view,
        ..
    } = snapshot;
    let empty = value.trim().is_empty();
    let long = value.chars().count() > CLAMP_AFTER_CHARS;
    v_flex()
        .id("resource-description")
        .test_support()
        .w_full()
        .gap_1()
        .child(label(kind, cx))
        .child(
            text_line(
                "resource-description-summary",
                if empty {
                    SharedString::from(empty_description(kind))
                } else {
                    value
                },
            )
            .debug_selector(|| "resource-description-summary".to_owned())
            .w_full()
            .text_size(px(RESOURCE_CONTENT_BODY_FONT_SIZE_PX))
            .line_height(px(RESOURCE_CONTENT_LINE_HEIGHT_PX))
            .text_color(if empty {
                cx.theme().muted_foreground
            } else {
                cx.theme().foreground
            })
            // Clamped, the label still carries the whole description.
            .when(long && !expanded, |this| {
                this.line_clamp(CLAMPED_LINES).text_ellipsis()
            }),
        )
        .when(long, |this| {
            this.child(
                div().child(
                    disclosure_button(
                        "resource-description-disclosure",
                        if expanded { SHOW_LESS } else { SHOW_MORE },
                        expanded,
                        cx,
                    )
                    .on_click(move |_, _, cx| {
                        if let Some(view) = view.upgrade() {
                            view.update(cx, |view, cx| {
                                view.toggle_description(cx);
                            });
                        }
                    }),
                ),
            )
        })
        .into_any_element()
}

fn render_editing(input: &Entity<TextareaState>, kind: ResourceKind, cx: &App) -> gpui::AnyElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(label(kind, cx))
        .child(
            div()
                .id("resource-description-editor")
                .debug_selector(|| "resource-description-editor".to_owned())
                .w_full()
                .child(
                    Textarea::new(input)
                        .aria_label("Resource description")
                        .appearance(true)
                        .w_full(),
                ),
        )
        .into_any_element()
}

pub(super) fn render_resource_description(
    snapshot: ResourceDescriptionSnapshot,
    cx: &App,
) -> gpui::AnyElement {
    if snapshot.editing {
        render_editing(&snapshot.input, snapshot.kind, cx)
    } else {
        render_reading(snapshot, cx)
    }
}
