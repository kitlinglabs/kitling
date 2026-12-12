//! Native macOS sheet window chrome and grouped form section primitives.
//!
//! A native sheet renders inside its own macOS child `NSWindow` (`WindowKind::Sheet`), so `AppKit`
//! owns the window corners, elevation shadow, parent dimming, and inactive traffic lights. These
//! primitives own only the interior layout: header hairline, scrollable body, grouped form
//! sections, and pinned footer bar.

use gpui::{
    AnyElement, App, Div, Hsla, IntoElement, ParentElement, RenderOnce, Role, SharedString,
    StyleRefinement, Styled, Window, WindowBackgroundAppearance, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, StyledExt as _, scroll::ScrollableElement as _, v_flex};

/// Uniform horizontal inset for native sheet headers, bodies, and footers.
pub const SHEET_INSET_X: f32 = 20.;
/// Vertical padding for a native sheet's header bar.
pub const SHEET_HEADER_PADDING_Y: f32 = 14.;
/// Vertical padding for a native sheet's body region.
pub const SHEET_BODY_PADDING_Y: f32 = 16.;
/// Vertical padding for a native sheet's footer action bar.
pub const SHEET_FOOTER_PADDING_Y: f32 = 12.;
/// Inner horizontal inset for rows inside a macOS grouped form section.
pub const GROUPED_ROW_INSET_X: f32 = 14.;
/// Inner vertical padding for rows inside a macOS grouped form section.
pub const GROUPED_ROW_INSET_Y: f32 = 10.;
/// Corner radius for grouped sections nested concentrically inside a native sheet.
pub const GROUPED_SECTION_RADIUS: f32 = 10.;
/// Focus ring allowance kept inside clipping scroll containers.
const SHEET_FOCUS_RING_ALLOWANCE: f32 = 3.;

/// How a native sheet window paints its background.
///
/// `Native` paints over `AppKit`'s `NSVisualEffectMaterial::Sheet` backdrop. `Solid` is used
/// when the platform reports no sheet backdrop: the macOS backdrop failed to install, or the
/// test platform, which is always opaque.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SheetSurfaceMode {
    Native,
    #[default]
    Solid,
}

impl SheetSurfaceMode {
    #[must_use]
    pub const fn from_effective_appearance(appearance: WindowBackgroundAppearance) -> Self {
        match appearance {
            WindowBackgroundAppearance::Sheet => Self::Native,
            _ => Self::Solid,
        }
    }

    #[must_use]
    pub const fn is_native(self) -> bool {
        matches!(self, Self::Native)
    }

    /// Returns the interior surface color for a sheet: subtly translucent over macOS's native sheet
    /// material while preserving Kitling's warm tone and WCAG AA text contrast, or solid when
    /// opaque.
    #[must_use]
    pub fn surface_background(self, popover: Hsla, is_dark: bool) -> Hsla {
        if self.is_native() {
            popover.opacity(if is_dark { 0.90 } else { 0.94 })
        } else {
            popover
        }
    }
}

/// A macOS `FormStyle.grouped`-inspired inset section container for sheet forms.
///
/// Children are separated by [`grouped_form_divider`] rather than per-field outer boxes.
#[must_use]
pub fn grouped_form_section(id: impl Into<SharedString>, cx: &App) -> gpui::Stateful<Div> {
    v_flex()
        .id(id.into())
        .w_full()
        .rounded(px(GROUPED_SECTION_RADIUS))
        .bg(cx.theme().group_box)
        .border_1()
        .border_color(cx.theme().border)
        .overflow_hidden()
}

/// Hairline horizontal divider between rows inside a [`grouped_form_section`].
#[must_use]
pub fn grouped_form_divider(cx: &App) -> Div {
    div()
        .w_full()
        .h(px(1.))
        .flex_shrink_0()
        .bg(cx.theme().border)
}

/// Standard padded row container inside a [`grouped_form_section`].
#[must_use]
pub fn grouped_form_row(id: impl Into<SharedString>) -> gpui::Stateful<Div> {
    v_flex()
        .id(id.into())
        .w_full()
        .px(px(GROUPED_ROW_INSET_X))
        .py(px(GROUPED_ROW_INSET_Y))
        .gap_1p5()
}

/// Full-window chrome for a native macOS sheet (`WindowKind::Sheet`).
#[derive(IntoElement)]
pub struct SheetWindowChrome {
    id: SharedString,
    accessible_title: SharedString,
    role: Role,
    header: Option<AnyElement>,
    body: Option<AnyElement>,
    footer: Option<AnyElement>,
    scrollable_body: bool,
    body_inset: bool,
    style: StyleRefinement,
}

/// Constructs a [`SheetWindowChrome`] named by `accessible_title` for `VoiceOver` and tests.
#[must_use]
pub fn sheet_window_chrome(
    id: impl Into<SharedString>,
    accessible_title: impl Into<SharedString>,
) -> SheetWindowChrome {
    SheetWindowChrome {
        id: id.into(),
        accessible_title: accessible_title.into(),
        role: Role::Dialog,
        header: None,
        body: None,
        footer: None,
        scrollable_body: false,
        body_inset: true,
        style: StyleRefinement::default(),
    }
}

impl SheetWindowChrome {
    /// Sets a plain-text sheet title in the standard macOS sheet header bar.
    #[must_use]
    pub fn title(self, title: impl Into<SharedString>) -> Self {
        let title = title.into();
        self.header(
            div()
                .text_base()
                .font_semibold()
                .line_height(gpui::relative(1.25))
                .child(title),
        )
    }

    /// Sets a custom header element (for example a title paired with a subtitle or action button).
    #[must_use]
    pub fn header(mut self, header: impl IntoElement) -> Self {
        self.header = Some(header.into_any_element());
        self
    }

    /// Sets the sheet's main content element.
    #[must_use]
    pub fn body(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self
    }

    /// Wraps the body in a vertical scrollbar container (use when the body does not manage its own
    /// scroll view).
    #[must_use]
    pub const fn scrollable_body(mut self, scrollable: bool) -> Self {
        self.scrollable_body = scrollable;
        self
    }

    /// Controls whether the body receives standard sheet insets (`true` by default).
    #[must_use]
    pub const fn body_inset(mut self, inset: bool) -> Self {
        self.body_inset = inset;
        self
    }

    /// Sets the pinned bottom action bar (typically a [`crate::primitives::sheet_footer::sheet_footer`]).
    #[must_use]
    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }

    /// Marks the sheet as an alert confirmation (`Role::AlertDialog`).
    #[must_use]
    pub const fn alert_dialog(mut self) -> Self {
        self.role = Role::AlertDialog;
        self
    }
}

impl Styled for SheetWindowChrome {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for SheetWindowChrome {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let surface_mode =
            SheetSurfaceMode::from_effective_appearance(window.background_appearance());
        let is_dark = cx.theme().mode.is_dark();
        let surface_bg = surface_mode.surface_background(cx.theme().popover, is_dark);
        let footer_bg = if is_dark {
            cx.theme().background.opacity(0.32)
        } else {
            cx.theme().muted.opacity(0.45)
        };
        let border = cx.theme().border;
        let has_header = self.header.is_some();

        let body_slot = self.body.map(|body| {
            if self.scrollable_body {
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .size_full()
                            .overflow_y_scrollbar()
                            .when(self.body_inset, |this| {
                                this.px(px(SHEET_INSET_X))
                                    .pt(px(if has_header {
                                        SHEET_BODY_PADDING_Y
                                    } else {
                                        SHEET_INSET_X
                                    }))
                                    .pb(px(SHEET_BODY_PADDING_Y + SHEET_FOCUS_RING_ALLOWANCE))
                            })
                            .child(body),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .when(self.body_inset, |this| {
                        this.px(px(SHEET_INSET_X))
                            .pt(px(if has_header {
                                SHEET_BODY_PADDING_Y
                            } else {
                                SHEET_INSET_X
                            }))
                            .pb(px(SHEET_BODY_PADDING_Y))
                    })
                    .child(body)
                    .into_any_element()
            }
        });

        v_flex()
            .id(self.id)
            .test_support()
            .role(self.role)
            .aria_label(self.accessible_title)
            .size_full()
            .bg(surface_bg)
            .text_color(cx.theme().popover_foreground)
            .refine_style(&self.style)
            .when_some(self.header, |this, header| {
                this.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .px(px(SHEET_INSET_X))
                        .pt(px(SHEET_HEADER_PADDING_Y + 4.))
                        .pb(px(SHEET_HEADER_PADDING_Y))
                        .border_b_1()
                        .border_color(border)
                        .child(header),
                )
            })
            .children(body_slot)
            .when_some(self.footer, |this, footer| {
                this.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .px(px(SHEET_INSET_X))
                        .py(px(SHEET_FOOTER_PADDING_Y))
                        .bg(footer_bg)
                        .border_t_1()
                        .border_color(border)
                        .child(footer),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_effective_sheet_uses_native_sheet_surface() {
        assert_eq!(
            SheetSurfaceMode::from_effective_appearance(WindowBackgroundAppearance::Sheet),
            SheetSurfaceMode::Native
        );
        for appearance in [
            WindowBackgroundAppearance::Opaque,
            WindowBackgroundAppearance::Transparent,
            WindowBackgroundAppearance::Blurred,
            WindowBackgroundAppearance::Sidebar,
            WindowBackgroundAppearance::MicaBackdrop,
            WindowBackgroundAppearance::MicaAltBackdrop,
        ] {
            assert_eq!(
                SheetSurfaceMode::from_effective_appearance(appearance),
                SheetSurfaceMode::Solid
            );
        }
    }

    /// Guards the vendored `gpui-pre` sheet backdrop patch.
    #[test]
    fn vendored_gpui_pre_patch_provides_the_sheet_backdrop() {
        assert_eq!(
            WindowBackgroundAppearance::Sheet.effective(true),
            WindowBackgroundAppearance::Sheet
        );
        assert_eq!(
            WindowBackgroundAppearance::Sheet.effective(false),
            WindowBackgroundAppearance::Opaque
        );
    }
}
