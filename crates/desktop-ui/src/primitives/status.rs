//! Status pills (a semantic [`Tone`] on `gpui_component::tag::Tag`) and inline status lines.
//!
//! Both are named, so a status is never conveyed by color alone. A pill is a `Role::Label`
//! read with the row it sits in; a line is a named `Role::Status` with an [`announce`] live
//! region inside, so it is announced when it appears or changes. Lists use pills; a settings row says its status in its description line
//! with [`status_line`] (or [`busy_line`] while work is in flight), and keeps its trailing side
//! for actions.

use gpui::{App, ElementId, Role, SharedString, div, prelude::*};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, h_flex,
    live_region::LiveRegion,
    spinner::Spinner,
    tag::{Tag, TagVariant},
};

/// Announces `text` politely when it appears or changes, without showing it.
///
/// It is a zero-size Kit `LiveRegion`. Put it inside the observed status element whose text it speaks (its id becomes
/// the region's parent id), so the status keeps its own role, name and test queries.
pub fn announce(status_id: impl Into<ElementId>, text: impl Into<SharedString>) -> LiveRegion {
    LiveRegion::new((status_id.into(), "live"), text)
        .absolute()
        .size_0()
        .overflow_hidden()
}

/// One line of text read as a label: it has an id and a `Role::Label` named by its text, so a
/// screen reader reaches it (an element with no role has no accessibility node).
pub fn text_line(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(text.clone())
        .child(text)
}

/// One muted line of text: a secondary fact or a quiet status beside the controls it explains.
/// A `Role::Label` named by its text; a line that is itself a status or alert takes that role.
pub fn muted_line(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    cx: &App,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    text_line(id, text)
        .text_sm()
        .text_color(cx.theme().muted_foreground)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tone {
    Neutral,
    Success,
    Warning,
    Error,
}

impl Tone {
    /// The icon a status line in this tone shows: a check, a warning triangle, or an info mark.
    #[must_use]
    pub const fn icon(self) -> IconName {
        match self {
            Self::Success => IconName::CircleCheck,
            Self::Warning | Self::Error => IconName::TriangleAlert,
            Self::Neutral => IconName::Info,
        }
    }

    const fn tag_variant(self) -> TagVariant {
        match self {
            Self::Neutral => TagVariant::Secondary,
            Self::Success => TagVariant::Success,
            Self::Warning => TagVariant::Warning,
            Self::Error => TagVariant::Danger,
        }
    }
}

impl Tone {
    fn text_color(self, cx: &App) -> gpui::Hsla {
        let theme = cx.theme();
        match self {
            Self::Neutral => theme.muted_foreground,
            Self::Success => theme.success,
            Self::Warning => theme.warning,
            Self::Error => theme.danger,
        }
    }
}

/// A status line: a small tone-colored icon and label, announced by its label.
pub fn status_line(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    icon: impl Into<Icon>,
    cx: &App,
) -> impl IntoElement {
    let label = label.into();
    line(id, label.clone(), label, tone, icon.into().size_3(), cx)
}

/// A status line for work in flight: an animated spinner and a muted label, announced by its
/// label.
pub fn busy_line(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let label = label.into();
    line(
        id,
        label.clone(),
        label,
        Tone::Neutral,
        Spinner::new().xsmall(),
        cx,
    )
}

/// A busy line whose shown words move on while it goes ("Drafting · 0:24") under a steady
/// `label`: the live region announces `label` once, not every time the shown words change.
pub fn ticking_busy_line(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    shown: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    line(
        id,
        label.into(),
        shown.into(),
        Tone::Neutral,
        Spinner::new().xsmall(),
        cx,
    )
}

/// A status line with no mark, for a status that is neither good nor bad news ("First run"):
/// its words sit flush with the text around them, announced by its label.
pub fn plain_status_line(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    cx: &App,
) -> impl IntoElement {
    let id = id.into();
    let label = label.into();
    div()
        .id(id.clone())
        .test_support()
        .role(Role::Status)
        .aria_label(label.clone())
        .child(announce(id, label.clone()))
        .min_w_0()
        .text_xs()
        .text_color(tone.text_color(cx))
        .child(label)
}

/// A status line announced by `label`, showing `shown` (the same words, except on a line whose
/// shown words tick).
fn line(
    id: impl Into<ElementId>,
    label: SharedString,
    shown: SharedString,
    tone: Tone,
    lead: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let id = id.into();
    div()
        .id(id.clone())
        .test_support()
        .role(Role::Status)
        .aria_label(label.clone())
        .child(announce(id, label))
        .child(
            h_flex()
                .gap_1()
                .text_xs()
                .text_color(tone.text_color(cx))
                .child(lead)
                // Shrinkable, so a long label wraps inside a narrow container.
                .child(div().min_w_0().child(shown)),
        )
}

/// A status pill, read as a label with the row it sits in.
pub fn badge(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    let label = label.into();
    pill(id, label.clone(), tag(tone).child(label))
}

/// A status pill led by `icon` ("Added" with a check): the icon is drawn, the label is read.
pub fn icon_badge(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    icon: IconName,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    let label = label.into();
    pill(
        id,
        label.clone(),
        tag(tone).child(Icon::new(icon).xsmall()).child(label),
    )
}

/// `tag` inside an observed `Role::Label` named `label`. The wrapper is a non-growing row, so
/// it is exactly the pill's size and sits where the pill did.
fn pill(
    id: impl Into<ElementId>,
    label: SharedString,
    tag: Tag,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(label)
        .flex()
        .flex_none()
        .child(tag)
}

fn tag(tone: Tone) -> Tag {
    Tag::new()
        .with_variant(tone.tag_variant())
        .outline()
        .small()
        .rounded_full()
        .gap_1()
        .flex_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, IntoElement, Render, Role, Window, div};
    use gpui_component::IconName;

    #[gpui::test]
    fn pills_are_named_labels_and_lines_are_named_statuses(cx: &mut gpui::TestAppContext) {
        struct Harness;
        impl Render for Harness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .child(badge("draft-status", "Unsaved changes", Tone::Warning))
                    .child(status_line(
                        "library-status",
                        "Watching",
                        Tone::Success,
                        IconName::CircleCheck,
                        cx,
                    ))
                    .child(busy_line("source-status", "Checking", cx))
            }
        }
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Harness);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            for (id, label, role) in [
                ("draft-status", "Unsaved changes", Role::Label),
                ("library-status", "Watching", Role::Status),
                ("source-status", "Checking", Role::Status),
            ] {
                let node = crate::rendered_node(window, id);
                assert_eq!(node.role(), Some(role));
                assert_eq!(node.label(), Some(label));
            }
        });
    }

    /// A status line keeps its observed node and holds a polite live region that speaks its
    /// steady label; a ticking line never announces its moving words.
    #[gpui::test]
    fn status_lines_announce_their_label_through_a_live_region(cx: &mut gpui::TestAppContext) {
        struct Harness;
        impl Render for Harness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .child(status_line(
                        "library-status",
                        "Watching",
                        Tone::Success,
                        IconName::CircleCheck,
                        cx,
                    ))
                    .child(ticking_busy_line(
                        "draft-status",
                        "Drafting",
                        "Drafting · 0:24",
                        cx,
                    ))
            }
        }
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Harness);
        cx.update(|window, _| window.force_a11y_active_for_tests(true));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let live: Vec<(Option<String>, Option<gpui::accesskit::Live>)> = cx.update(|window, _| {
            let tree = window
                .last_a11y_tree()
                .unwrap_or_else(|| panic!("no accessibility tree was built"));
            tree.nodes
                .iter()
                .filter(|(_, node)| node.live().is_some())
                .map(|(_, node)| (node.label().map(str::to_owned), node.live()))
                .collect()
        });
        assert_eq!(
            live,
            [
                (
                    Some("Watching".to_owned()),
                    Some(gpui::accesskit::Live::Polite)
                ),
                (
                    Some("Drafting".to_owned()),
                    Some(gpui::accesskit::Live::Polite)
                ),
            ]
        );
        cx.update(|window, _| {
            let status = crate::rendered_node(window, "library-status");
            assert_eq!(status.role(), Some(Role::Status));
            assert_eq!(status.label(), Some("Watching"));
        });
    }

    #[gpui::test]
    fn text_and_muted_lines_are_named_labels(cx: &mut gpui::TestAppContext) {
        struct Harness;
        impl Render for Harness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .child(text_line("notes-empty", "No notes yet"))
                    .child(muted_line("files-hint", "Files you add appear here", cx))
            }
        }
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Harness);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            for (id, label) in [
                ("notes-empty", "No notes yet"),
                ("files-hint", "Files you add appear here"),
            ] {
                let node = crate::rendered_node(window, id);
                assert_eq!(node.role(), Some(Role::Label));
                assert_eq!(node.label(), Some(label));
            }
        });
    }
}
