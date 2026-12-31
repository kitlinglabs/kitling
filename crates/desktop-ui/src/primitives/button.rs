use gpui::{
    Action, App, AsKeystroke as _, ElementId, Hsla, InteractiveElement as _, KeyBinding,
    KeyContext, Keystroke, NoAction, ParentElement as _, SharedString, Styled as _, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    kbd::Kbd,
};

const ACTIVATION_CONTEXT: &str = "ButtonActivation";

/// Binds Enter and Space to `NoAction` in a claiming button's key context.
///
/// `NoAction` in the button's own context outranks every ancestor binding for the same
/// keystroke, so the press reaches the button's keyboard click instead. Call it once at
/// startup, after `gpui_component::init`.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", NoAction, Some(ACTIVATION_CONTEXT)),
        KeyBinding::new("space", NoAction, Some(ACTIVATION_CONTEXT)),
    ]);
}

/// Keeps Enter and Space for the focused button.
///
/// Every button built in this module claims them, so a page, list or grid that binds those keys
/// never swallows its activation. Another button inside such a region claims them itself.
pub trait ClaimActivationKeys: Sized {
    #[must_use]
    fn claim_activation_keys(self) -> Self;
}

impl ClaimActivationKeys for gpui_base::Button {
    fn claim_activation_keys(self) -> Self {
        self.key_context(ACTIVATION_CONTEXT)
    }
}

impl ClaimActivationKeys for Button {
    fn claim_activation_keys(self) -> Self {
        self.key_context(ACTIVATION_CONTEXT)
    }
}

pub const CONTROL_HEIGHT: f32 = 28.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ButtonRole {
    Primary,
    Neutral,
    Destructive,
    DestructivePrimary,
}

#[must_use]
pub fn button(id: impl Into<ElementId>, role: ButtonRole) -> Button {
    let button = compact(id);
    match role {
        ButtonRole::Primary => button.primary(),
        ButtonRole::Neutral => button.secondary(),
        ButtonRole::Destructive => button.danger().outline(),
        ButtonRole::DestructivePrimary => button.danger(),
    }
}

/// A borderless toolbar button: transparent at rest, the neutral secondary fill on hover (as the
/// segmented layout toggle uses), and the selected fill the stock ghost variant uses.
///
/// The stock ghost hover tints the glyph with the accent and fills with half the accent tint,
/// which reads as a glyph color change with no hover shape in the dark theme. Orange stays
/// reserved for selection and primary actions.
pub fn toolbar_button(id: impl Into<ElementId>, cx: &App) -> Button {
    let theme = cx.theme();
    compact(id).custom(
        ButtonCustomVariant::new(cx)
            .color(theme.transparent)
            .foreground(theme.secondary_foreground)
            .hover(theme.secondary_hover)
            .active(theme.secondary_active),
    )
}

/// Translucent hover/active fill for icon buttons rendered over the sidebar (native glass or
/// solid fallback) so hover lifts brightness instead of punching an opaque dark rectangle.
fn sidebar_button_variant(foreground: Hsla, cx: &App) -> ButtonCustomVariant {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let base = theme.sidebar_foreground;
    ButtonCustomVariant::new(cx)
        .color(theme.transparent)
        .foreground(foreground)
        .hover_foreground(base)
        .hover(base.opacity(if is_dark { 0.14 } else { 0.08 }))
        .active(base.opacity(if is_dark { 0.22 } else { 0.14 }))
}

/// A borderless button whose words read as the muted text around them.
///
/// Transparent at rest, the toolbar's neutral fill on hover, when its words turn to the
/// foreground. For quiet prompts such as "Show more"; a fact's value that opens something
/// ("2 versions, changed 2m ago ›") is a [`quiet_open_button`].
pub fn quiet_button(id: impl Into<ElementId>, cx: &App) -> Button {
    compact(id).custom(quiet_variant(cx))
}

/// The quiet look on its own, for a button that keeps its own size.
pub(super) fn quiet_variant(cx: &App) -> ButtonCustomVariant {
    let theme = cx.theme();
    ButtonCustomVariant::new(cx)
        .color(theme.transparent)
        .foreground(theme.muted_foreground)
        .hover_foreground(theme.foreground)
        .hover(theme.secondary_hover)
        .active(theme.secondary_active)
}

/// A labelled chevron that shows or hides the content beneath it.
///
/// The label names what it reveals ("1 kept as yours"), not the act ("Show details"). The
/// chevron points right while closed and down while open, and the button reports `open` as its
/// expanded state.
pub fn disclosure_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    open: bool,
    cx: &App,
) -> Button {
    quiet_button(id, cx)
        .label(label)
        .icon(if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        })
        .aria_expanded(open)
}

/// A quiet button that goes to another place in the app, with a trailing chevron.
///
/// For a fact's value that opens something ("2 versions, changed 2m ago") and a count that
/// opens what it counts. A web page is an [`external_link`].
pub fn quiet_open_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Button {
    quiet_button(id, cx)
        .label(label)
        .child(Icon::new(IconName::ChevronRight).xsmall())
}

/// Text that opens `url` in the browser: the link look and role, a trailing external-link
/// icon, the URL as its tooltip, and "<label>, opens in your browser" as its name.
///
/// The caller provides `on_click`, and may name it differently with `.accessibility_label(..)`
/// afterwards. The only link in Kitling: anything that stays in the app is a button.
pub fn external_link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    url: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    Button::new(id)
        .claim_activation_keys()
        .link()
        .accessibility_label(format!("{label}, opens in your browser"))
        .label(label)
        .child(Icon::new(IconName::ExternalLink).xsmall())
        .tooltip(url)
}

/// The height of a metadata chip, and of any plain text beside chips.
pub const CHIP_HEIGHT: f32 = 24.;
/// A chip's own side padding. A bar that starts with a quiet chip moves out by this much, so
/// its words, not its invisible box, start on the column's edge.
pub const CHIP_PADDING: f32 = 8.;

fn chip(button: Button) -> Button {
    button
        .claim_activation_keys()
        .xsmall()
        .rounded(px(CHIP_HEIGHT / 2.))
        .h(px(CHIP_HEIGHT))
        .px(px(CHIP_PADDING))
}

/// A filled pill in a document's metadata bar, at metadata scale (`text_xs`).
///
/// For the one or two facts a person acts on most (who has it, what to type).
pub fn chip_button(id: impl Into<ElementId>) -> Button {
    chip(Button::new(id).secondary())
}

/// A [`chip_button`] without its fill until hovered, in muted text, for the quieter facts.
pub fn quiet_chip_button(id: impl Into<ElementId>, cx: &App) -> Button {
    chip(Button::new(id).custom(quiet_variant(cx)))
}

fn compact(id: impl Into<ElementId>) -> Button {
    Button::new(id)
        .claim_activation_keys()
        .small()
        .h(px(CONTROL_HEIGHT))
        .min_w(px(CONTROL_HEIGHT))
}

/// The refresh glyph for `Icon::empty().path(..)`: gpui-component's default names have none.
pub const REFRESH_ICON_PATH: &str = "ui/refresh-cw.svg";
pub const DOWNLOAD_ICON_PATH: &str = "ui/download.svg";
pub const GITHUB_ICON_PATH: &str = "ui/github.svg";
/// Quick open's glyph. The magnifier is a page's own search.
pub const QUICK_OPEN_ICON_PATH: &str = "ui/zap.svg";

/// An icon-only toolbar button whose accessible name and tooltip are the same `label`.
///
/// Callers still own `on_click`.
pub fn icon_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: impl Into<Icon>,
    cx: &App,
) -> Button {
    let label = label.into();
    toolbar_button(id, cx)
        .icon(icon.into())
        .accessibility_label(label.clone())
        .tooltip(label)
}

/// An icon-only button for the sidebar chrome (titlebar strip and footer).
///
/// Uses translucent foreground-alpha hover and active fills so hovering lifts cleanly over
/// native macOS sidebar glass instead of punching an opaque darker box.
pub fn sidebar_icon_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: impl Into<Icon>,
    cx: &App,
) -> Button {
    let label = label.into();
    compact(id)
        .custom(sidebar_button_variant(cx.theme().sidebar_foreground, cx))
        .icon(icon.into())
        .accessibility_label(label.clone())
        .tooltip(label)
}

/// A borderless sidebar chrome button holding the caller's own content.
///
/// It has the sidebar icon buttons' translucent hover, in the muted ink (the footer's harnesses
/// button). Callers name it with `accessibility_label` and own `on_click`.
pub fn sidebar_chrome_button(id: impl Into<ElementId>, cx: &App) -> Button {
    compact(id).custom(sidebar_button_variant(
        cx.theme().sidebar_foreground.opacity(0.72),
        cx,
    ))
}

/// A full-width sidebar chrome button that opens Quick open: its glyph, its label, and, at the
/// trailing edge, the shortcut that opens it.
///
/// A quiet field fill at rest that lifts on hover like the other sidebar chrome, so it reads as
/// a place to type without being a text field. Callers own `on_click`.
pub fn sidebar_search_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    shortcut: Option<Keystroke>,
    cx: &App,
) -> Button {
    let label = label.into();
    let theme = cx.theme();
    let muted = theme.sidebar_foreground.opacity(0.72);
    compact(id)
        .w_full()
        .custom(
            sidebar_button_variant(muted, cx).color(
                theme
                    .sidebar_foreground
                    .opacity(if theme.mode.is_dark() { 0.07 } else { 0.05 }),
            ),
        )
        .icon(Icon::empty().path(QUICK_OPEN_ICON_PATH).xsmall())
        .label(label.clone())
        .child(div().flex_1())
        .when_some(shortcut, |button, shortcut| {
            button.child(Kbd::new(shortcut).appearance(false).text_color(muted))
        })
        .accessibility_label(label)
}

/// A compact `20×20px` trailing action button inside a `28px` sidebar row (such as a suggestion
/// dismiss control).
///
/// Quietly dimmed at rest (`0.45` foreground) and lifted to full `sidebar_foreground` with a
/// translucent wash on hover, with a concentric `5px` radius that leaves breathing room inside
/// the row pill.
pub fn sidebar_row_icon_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: impl Into<Icon>,
    cx: &App,
) -> Button {
    let label = label.into();
    Button::new(id)
        .xsmall()
        .rounded(px(5.))
        .custom(sidebar_button_variant(
            cx.theme().sidebar_foreground.opacity(0.45),
            cx,
        ))
        .icon(icon.into())
        .accessibility_label(label.clone())
        .tooltip(label)
        .claim_activation_keys()
}

/// The first keystroke of the keymap binding that triggers `action` in the key `context`.
///
/// It resolves the binding the way GPUI's dispatch does (the latest matching binding that no other
/// binding shadows), so shortcut hints always show the key that works.
pub fn binding_keystroke(action: &dyn Action, context: &str, cx: &App) -> Option<Keystroke> {
    let context_stack = [KeyContext::parse(context).ok()?];
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let binding = keymap.bindings_for_action(action).rev().find(|binding| {
        let (bindings, _) = keymap.bindings_for_input(binding.keystrokes(), &context_stack);
        bindings
            .first()
            .is_some_and(|found| found.action().partial_eq(action))
    })?;
    Some(binding.keystrokes().first()?.as_keystroke().clone())
}

pub fn keyshortcut(action: &dyn Action, context: &str, cx: &App) -> Option<SharedString> {
    let keystroke = binding_keystroke(action, context, cx)?;
    let modifiers = keystroke.modifiers;
    let mut shortcut = String::with_capacity(24);
    for (held, name) in [
        (modifiers.platform, "Command"),
        (modifiers.control, "Control"),
        (modifiers.alt, "Alt"),
        (modifiers.shift, "Shift"),
    ] {
        if held {
            if !shortcut.is_empty() {
                shortcut.push('+');
            }
            shortcut.push_str(name);
        }
    }
    if !shortcut.is_empty() {
        shortcut.push('+');
    }
    let mut key = keystroke.key.chars();
    if let Some(first) = key.next() {
        shortcut.extend(first.to_uppercase());
        shortcut.push_str(key.as_str());
    }
    Some(shortcut.into())
}

#[cfg(test)]
#[path = "button_tests.rs"]
mod tests;
