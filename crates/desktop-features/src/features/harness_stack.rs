//! Overlapping horizontal stack of AI harness brand-mark avatars.

use std::sync::Arc;

use domain::harness::HarnessId;
use gpui::{
    App, ElementId, Hsla, IntoElement, RenderOnce, Role, SharedString, StyleRefinement, Styled,
    Window, div, prelude::*, px, relative,
};
use gpui_base::{LayoutDirection, LogicalStyledExt as _, TestSupportExt as _};
use gpui_component::{ActiveTheme as _, StyledExt as _, h_flex, tooltip::Tooltip};

use crate::features::harness_icons;

/// Width of the background cutout ring around each disc (`border_2`).
const AVATAR_RING_PX: f32 = 2.;

/// The disc geometry: outer diameter (cutout ring included), overlap, and brand-mark size.
#[derive(Clone, Copy)]
struct DiscSize {
    disc: f32,
    overlap: f32,
    icon: f32,
}

/// The detail pane's `Harnesses` fact.
const REGULAR: DiscSize = DiscSize {
    disc: 24.,
    overlap: 6.,
    icon: 12.,
};

/// The sidebar footer's harnesses button, at the scale of the sidebar's 13 px labels.
const SMALL: DiscSize = DiscSize {
    disc: 20.,
    overlap: 5.,
    icon: 10.,
};
/// Font size of the `+N` label inside the overflow disc.
const OVERFLOW_TEXT_SIZE_PX: f32 = 10.;
/// Default maximum number of visible harness discs before collapsing the remainder into `+N`.
pub const DEFAULT_LIMIT: usize = 6;

/// Horizontal overlapping avatar stack displaying the AI harnesses a Resource is available in.
///
/// The group itself carries the comma-joined accessible name of every harness (including any
/// collapsed into the `+N` overflow disc), while each individual disc is `aria_hidden` and
/// provides a hover tooltip naming its harness (or the collapsed harnesses for `+N`).
#[derive(IntoElement)]
pub struct HarnessAvatarStack {
    id: ElementId,
    harnesses: Arc<[HarnessId]>,
    limit: usize,
    size: DiscSize,
    cutout: Option<Hsla>,
    style: StyleRefinement,
}

impl HarnessAvatarStack {
    /// Creates an avatar stack for `harnesses` with the default visible disc limit.
    #[must_use]
    pub fn new(id: impl Into<ElementId>, harnesses: impl Into<Arc<[HarnessId]>>) -> Self {
        Self {
            id: id.into(),
            harnesses: harnesses.into(),
            limit: DEFAULT_LIMIT,
            size: REGULAR,
            cutout: None,
            style: StyleRefinement::default(),
        }
    }

    /// Smaller discs, for the sidebar footer.
    #[must_use]
    pub const fn small(mut self) -> Self {
        self.size = SMALL;
        self
    }

    /// The surface the stack sits on, which each disc's ring cuts out of the one before it.
    /// Defaults to the window background; a stack on a tinted band or the sidebar passes that
    /// surface so the overlap shows no halo.
    #[must_use]
    pub const fn cutout(mut self, surface: Hsla) -> Self {
        self.cutout = Some(surface);
        self
    }

    /// Sets the maximum number of visible harness discs before showing a `+N` overflow disc.
    #[must_use]
    pub const fn limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }
}

impl Styled for HarnessAvatarStack {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for HarnessAvatarStack {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let rtl = LayoutDirection::global(cx).is_rtl();
        let accessible_label = joined_names(&self.harnesses);
        let visible_count = self.harnesses.len().min(self.limit);
        let overflow = (self.limit > 0 && self.harnesses.len() > self.limit)
            .then(|| &self.harnesses[visible_count..]);
        let parent_id = Arc::new(self.id.clone());
        let disc = Disc {
            size: self.size,
            cutout: self.cutout.unwrap_or(cx.theme().background),
        };

        let stack = h_flex()
            .items_center()
            // Pull the leading disc's invisible cutout ring back to the column's start edge so
            // its visible border aligns flush with sibling fact values.
            .ms(px(-AVATAR_RING_PX), cx)
            // Paint later discs first so earlier discs sit on top; reverse the row in LTR so the
            // first disc still leads on the start edge.
            .when(!rtl, Styled::flex_row_reverse)
            .when_some(overflow, |this, rest| {
                let overflow_id = ElementId::NamedChild(
                    Arc::clone(&parent_id),
                    SharedString::new_static("overflow"),
                );
                let tooltip_text = joined_names(rest);
                this.child(overflow_disc(
                    overflow_id,
                    rest.len(),
                    tooltip_text,
                    disc,
                    cx,
                ))
            })
            .children(
                self.harnesses
                    .iter()
                    .copied()
                    .take(visible_count)
                    .enumerate()
                    .rev()
                    .map(|(ix, harness)| {
                        let disc_id = ElementId::NamedChild(
                            Arc::clone(&parent_id),
                            SharedString::from(format!("item-{ix}")),
                        );
                        harness_disc(disc_id, harness, ix > 0, is_dark, disc, cx)
                    }),
            );

        h_flex()
            .id(self.id)
            .test_support()
            .role(Role::Group)
            .aria_label(accessible_label)
            .items_center()
            .refine_style(&self.style)
            .child(stack)
    }
}

fn joined_names(harnesses: &[HarnessId]) -> SharedString {
    let mut joined = String::new();
    for (index, harness) in harnesses.iter().enumerate() {
        if index > 0 {
            joined.push_str(", ");
        }
        joined.push_str(runtime::harness_catalog::display_name(*harness));
    }
    joined.into()
}

/// One disc's size and the surface its ring cuts out.
#[derive(Clone, Copy)]
struct Disc {
    size: DiscSize,
    cutout: Hsla,
}

fn harness_disc(
    id: ElementId,
    harness: HarnessId,
    overlap: bool,
    is_dark: bool,
    disc: Disc,
    cx: &App,
) -> impl IntoElement {
    let name = runtime::harness_catalog::display_name(harness);
    div()
        .id(id)
        .flex()
        .size(px(disc.size.disc))
        .flex_none()
        .rounded_full()
        .border_2()
        .border_color(disc.cutout)
        .bg(disc.cutout)
        .aria_hidden(true)
        .when(overlap, |this| this.ms(px(-disc.size.overlap), cx))
        .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().group_box)
                .text_color(cx.theme().foreground)
                .child(harness_icons::icon_with_size(
                    harness,
                    is_dark,
                    px(disc.size.icon),
                )),
        )
}

fn overflow_disc(
    id: ElementId,
    count: usize,
    tooltip_text: SharedString,
    disc: Disc,
    cx: &App,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .size(px(disc.size.disc))
        .flex_none()
        .rounded_full()
        .border_2()
        .border_color(disc.cutout)
        .bg(disc.cutout)
        .aria_hidden(true)
        .ms(px(-disc.size.overlap), cx)
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary)
                .text_size(px(OVERFLOW_TEXT_SIZE_PX))
                .line_height(relative(1.))
                .font_medium()
                .text_color(cx.theme().muted_foreground)
                .child(format!("+{count}")),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, accesskit};

    struct StackHost {
        harnesses: Arc<[HarnessId]>,
        limit: usize,
    }

    impl Render for StackHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(
                HarnessAvatarStack::new("test-harness-stack", Arc::clone(&self.harnesses))
                    .limit(self.limit),
            )
        }
    }

    #[gpui::test]
    fn group_exposes_comma_joined_names_and_hides_inner_discs(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let harnesses: Arc<[HarnessId]> =
            Arc::from([HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor]);
        let (_, cx) = cx.add_window_view(|_, _| StackHost {
            harnesses,
            limit: DEFAULT_LIMIT,
        });
        cx.update(|window, cx| {
            window.force_a11y_active_for_tests(true);
            window.draw(cx).clear(cx);
            let group = desktop_ui::rendered_node(window, "test-harness-stack");
            assert_eq!(group.role(), Some(Role::Group));
            assert_eq!(group.label(), Some("Claude Code, Codex, Cursor"));

            let tree = window
                .last_a11y_tree()
                .unwrap_or_else(|| panic!("expected accessibility tree"));
            let (_, group_node) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == accesskit::Role::Group
                        && node.label() == Some("Claude Code, Codex, Cursor")
                })
                .unwrap_or_else(|| panic!("expected Group node in accessibility tree"));
            assert!(!group_node.is_hidden());
            let hidden_children = group_node
                .children()
                .iter()
                .filter_map(|child_id| {
                    tree.nodes
                        .iter()
                        .find(|(id, _)| id == child_id)
                        .map(|(_, node)| node)
                })
                .collect::<Vec<_>>();
            assert!(
                hidden_children.iter().all(|node| node.is_hidden()),
                "every inner disc inside the group must be aria_hidden"
            );
            for ix in 0..3 {
                let child_id = ElementId::NamedChild(
                    Arc::new(ElementId::from("test-harness-stack")),
                    SharedString::from(format!("item-{ix}")),
                );
                assert!(
                    gpui_base::test_support::find(window, &[], &child_id).is_none(),
                    "inner disc {ix} must not surface in observed accessibility nodes"
                );
            }
        });
    }

    #[gpui::test]
    fn overflow_preserves_all_harness_names_in_group_label(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let harnesses: Arc<[HarnessId]> = Arc::from([
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::Cursor,
            HarnessId::Gemini,
            HarnessId::OpenCode,
        ]);
        let (_, cx) = cx.add_window_view(|_, _| StackHost {
            harnesses,
            limit: 3,
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let group = desktop_ui::rendered_node(window, "test-harness-stack");
            assert_eq!(group.role(), Some(Role::Group));
            assert_eq!(
                group.label(),
                Some("Claude Code, Codex, Cursor, Gemini CLI, OpenCode")
            );
        });
    }

    #[gpui::test]
    fn empty_harness_slice_renders_without_panicking(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| StackHost {
            harnesses: Arc::from([]),
            limit: DEFAULT_LIMIT,
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let group = desktop_ui::rendered_node(window, "test-harness-stack");
            assert_eq!(group.role(), Some(Role::Group));
            assert_eq!(group.label(), Some(""));
        });
    }
}
