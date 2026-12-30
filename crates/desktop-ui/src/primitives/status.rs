//! Status pills (a semantic [`Tone`] on `gpui_component::tag::Tag`) and inline status lines.
//!
//! Both are named, so a status is never conveyed by color alone. A pill is a `Role::Label` read
//! with the row it sits in; a line is a named `Role::Status` with an
//! [`announce`] live region inside, so it is announced when it appears or changes. Lists use
//! pills; a settings row says its status in its description line with [`status_line`] (or
//! [`busy_line`] while work is in flight), and keeps its trailing side for actions.

use gpui::{App, ElementId, Role, SharedString, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, h_flex,
    live_region::LiveRegion,
    spinner::Spinner,
    tag::{Tag, TagVariant},
};

/// Announces `text` politely when it appears or changes, without showing it.
///
/// It is a zero-size Kit `LiveRegion`. Put it inside the observed status element whose text it
/// speaks (its id becomes the region's parent id), so the status keeps its own role, name and
/// test queries.
pub fn announce(status_id: impl Into<ElementId>, text: impl Into<SharedString>) -> LiveRegion {
    LiveRegion::new((status_id.into(), "live"), text)
        .absolute()
        .size_0()
        .overflow_hidden()
}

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

    /// The text colour of a line or icon in this tone: muted when neutral.
    #[must_use]
    pub fn text_color(self, cx: &App) -> gpui::Hsla {
        let theme = cx.theme();
        match self {
            Self::Neutral => theme.muted_foreground,
            Self::Success => theme.success,
            Self::Warning => theme.warning,
            Self::Error => theme.danger,
        }
    }
}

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

/// A status said in words alone, small and in its tone's colour, announced when it appears or
/// changes. Style it further (size, padding, alignment) as its place needs.
pub fn plain_status_line(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    cx: &App,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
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

/// A warning said in a sentence beside a triangle in its tone's colour.
///
/// The words take the body colour and wrap beside the mark. It is a status named by its words;
/// an error that must interrupt sets `.role(Role::Alert)`.
pub fn warning_line(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    tone: Tone,
    cx: &App,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    let text = text.into();
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .items_start()
        .gap_2()
        .text_sm()
        .child(
            Icon::new(IconName::TriangleAlert)
                .size_4()
                .flex_none()
                .mt_0p5()
                .text_color(tone.text_color(cx)),
        )
        .child(
            div()
                .min_w_0()
                .text_color(cx.theme().foreground)
                .child(text),
        )
}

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

pub fn badge(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    pill(id, label.into(), tone, None)
}

pub fn icon_badge(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    icon: IconName,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    pill(id, label.into(), tone, Some(icon))
}

fn pill(
    id: impl Into<ElementId>,
    label: SharedString,
    tone: Tone,
    icon: Option<IconName>,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(label.clone())
        .flex()
        .flex_none()
        .child(Pill { label, tone, icon })
}

/// How every pill looks. The Kit's small tag is 10px text, and its neutral outline is the
/// hairline border, which all but disappears on the dark theme.
#[derive(IntoElement)]
struct Pill {
    label: SharedString,
    tone: Tone,
    icon: Option<IconName>,
}

impl RenderOnce for Pill {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        Tag::new()
            .with_variant(self.tone.tag_variant())
            .outline()
            .small()
            .rounded_full()
            .gap_1()
            .flex_none()
            .text_xs()
            .py(px(1.))
            .when(self.tone == Tone::Neutral, |this| {
                this.border_color(cx.theme().muted_foreground.opacity(0.5))
            })
            .children(self.icon.map(|icon| Icon::new(icon).xsmall()))
            .child(self.label)
    }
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
                    .child(warning_line(
                        "share-warning",
                        "Not a marketplace yet.",
                        Tone::Warning,
                        cx,
                    ))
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
                ("share-warning", "Not a marketplace yet.", Role::Status),
            ] {
                let node = crate::rendered_node(window, id);
                assert_eq!(node.role(), Some(role));
                assert_eq!(node.label(), Some(label));
            }
        });
    }

    /// A ticking line never announces its moving words.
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
                        "Drafting (0:24)",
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
