//! Shared action-button appearance. Feature views own labels and behavior.

use gpui::{
    Action, App, AsKeystroke as _, ElementId, InteractiveElement as _, KeyBinding, KeyContext,
    Keystroke, NoAction, SharedString, Styled as _, px,
};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
};

/// The key context of a focused button that claims its activation keys.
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

/// Lets a Kit `Button` keep Enter and Space when an ancestor binds them.
pub trait ClaimActivationKeys: Sized {
    /// Sets whether Enter and Space activate the focused button even when an ancestor key
    /// context binds those keys (a list that opens its selected row on Enter, say).
    ///
    /// By default an ancestor binding wins, so a dialog's Enter can confirm it while one of its
    /// buttons has focus. Claiming gives the button its own key context ([`init`] binds the
    /// keys there), which replaces a key context set on the button itself.
    #[must_use]
    fn claim_activation_keys(self, claim: bool) -> Self;
}

impl ClaimActivationKeys for gpui_base::Button {
    fn claim_activation_keys(self, claim: bool) -> Self {
        if claim {
            self.key_context(ACTIVATION_CONTEXT)
        } else {
            self
        }
    }
}

impl ClaimActivationKeys for Button {
    fn claim_activation_keys(self, claim: bool) -> Self {
        if claim {
            self.key_context(ACTIVATION_CONTEXT)
        } else {
            self
        }
    }
}

/// The one height for buttons and segmented choices, so controls in a row line up.
pub const CONTROL_HEIGHT: f32 = 28.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ButtonRole {
    Primary,
    Neutral,
    Destructive,
}

/// Use theme-owned corners and colors, with one compact desktop control height.
/// Icon-only toolbar buttons use the same square hit area as labeled controls.
pub fn button(id: impl Into<ElementId>, role: ButtonRole) -> Button {
    let button = compact(id);
    match role {
        ButtonRole::Primary => button.primary(),
        ButtonRole::Neutral => button,
        ButtonRole::Destructive => button.danger().outline(),
    }
}

/// A borderless toolbar button: transparent at rest, the neutral secondary fill on hover (as the
/// segmented layout toggle uses), and the selected
/// fill the stock ghost variant uses.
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

/// A borderless button whose words read as the muted text around them.
///
/// Transparent at rest, the toolbar's neutral fill on hover, when its words turn to the
/// foreground. For a fact's value that opens something ("2 versions · changed 2m ago ›") and
/// quiet prompts such as "Add tag…".
pub fn quiet_button(id: impl Into<ElementId>, cx: &App) -> Button {
    let theme = cx.theme();
    compact(id).custom(
        ButtonCustomVariant::new(cx)
            .color(theme.transparent)
            .foreground(theme.muted_foreground)
            .hover_foreground(theme.foreground)
            .hover(theme.secondary_hover)
            .active(theme.secondary_active),
    )
}

/// A tag on an item, as a soft pill.
///
/// The muted fill with no border, full radius, at metadata scale (`text_xs`, 2 px above and
/// below its words, 8 px beside them). It opens its tag, so it is a button and takes focus, but
/// it reads as a label on the item, not an action.
pub fn tag_button(id: impl Into<ElementId>) -> Button {
    Button::new(id)
        .secondary()
        .xsmall()
        .rounded(px(TAG_HEIGHT / 2.))
        .h(px(TAG_HEIGHT))
        .px_2()
}

/// A tag pill's height: one `text_xs` line and its 2 px padding.
const TAG_HEIGHT: f32 = 20.;

fn compact(id: impl Into<ElementId>) -> Button {
    Button::new(id)
        .small()
        .h(px(CONTROL_HEIGHT))
        .min_w(px(CONTROL_HEIGHT))
}

/// The refresh glyph for `Icon::empty().path(..)`: gpui-component's default names have none.
pub const REFRESH_ICON_PATH: &str = "ui/refresh-cw.svg";
/// The download glyph for `Icon::empty().path(..)`, before an install count.
pub const DOWNLOAD_ICON_PATH: &str = "ui/download.svg";
/// The GitHub mark for `Icon::empty().path(..)`, on links to a GitHub page.
pub const GITHUB_ICON_PATH: &str = "ui/github.svg";

/// An icon-only toolbar button whose accessible name and tooltip are the same `label`.
///
/// It claims Enter and Space while focused, so a list or grid binding those keys never
/// swallows its activation. Callers still own `on_click`.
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
        .claim_activation_keys(true)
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

/// The `aria-keyshortcuts` value of [`binding_keystroke`]; `None` when nothing binds the action.
pub fn keyshortcut(action: &dyn Action, context: &str, cx: &App) -> Option<SharedString> {
    let keystroke = binding_keystroke(action, context, cx)?;
    let modifiers = keystroke.modifiers;
    let mut parts: Vec<String> = [
        (modifiers.platform, "Command"),
        (modifiers.control, "Control"),
        (modifiers.alt, "Alt"),
        (modifiers.shift, "Shift"),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .map(|(_, name)| name.to_owned())
    .collect();
    let mut key = keystroke.key.chars();
    parts.push(key.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(key).collect()
    }));
    Some(parts.join("+").into())
}

#[cfg(test)]
#[path = "button_tests.rs"]
mod tests;
