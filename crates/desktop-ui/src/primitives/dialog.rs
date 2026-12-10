//! Kitling's modal dialog surface contract.

use gpui::{App, Pixels, Styled as _, px};
use gpui_component::{ActiveTheme as _, dialog::Dialog};

/// Uniform inset around a modal dialog's title, body, and footer.
pub const MODAL_PADDING: Pixels = px(24.);

/// Applies Kitling's elevated modal surface, boundary, and padding to a [`Dialog`].
///
/// Every modal dialog shares one surface (`popover`), one frame (`window_border`), and one
/// inset (`MODAL_PADDING`) without a corner close button; callers refine width, height, or
/// zero-inset chrome (such as the command palette) afterwards.
#[must_use]
pub fn modal_dialog(dialog: Dialog, cx: &App) -> Dialog {
    dialog
        .bg(cx.theme().popover)
        .border_color(cx.theme().window_border)
        .p(MODAL_PADDING)
        .close_button(false)
}
