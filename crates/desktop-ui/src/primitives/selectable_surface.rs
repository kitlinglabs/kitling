//! Kitling's selectable tile treatment, shared by option tiles and grid cards.

use gpui::{App, StatefulInteractiveElement, Styled, prelude::FluentBuilder};
use gpui_component::ActiveTheme as _;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurfaceFill {
    Raised,
    Flush,
    Transparent,
}

pub trait SelectableSurface: StatefulInteractiveElement + Styled + FluentBuilder + Sized {
    #[must_use]
    fn selectable_surface(
        self,
        fill: SurfaceFill,
        selected: bool,
        disabled: bool,
        cx: &App,
    ) -> Self {
        let theme = cx.theme();
        self.rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(match (selected, fill) {
                (true, _) => theme.list_active,
                (false, SurfaceFill::Raised) => theme.secondary,
                (false, SurfaceFill::Flush) => theme.background,
                (false, SurfaceFill::Transparent) => theme.transparent,
            })
            .when(disabled, |this| this.opacity(0.55))
            .when(!disabled, Styled::cursor_pointer)
            .when(!disabled && !selected, |this| {
                this.hover(|style| style.bg(theme.list_hover).text_color(theme.foreground))
                    .active(|style| style.bg(theme.secondary_active))
            })
            // A band inside the ring border: a selected surface's border can be the color of
            // `ring`, and focus must still read apart from selection. Inset, so a translucent
            // selection tint never shows a shadow through it.
            .focus_visible(|style| {
                style.border_color(theme.ring).shadow(vec![gpui::BoxShadow {
                    color: theme.ring,
                    offset: gpui::point(gpui::px(0.), gpui::px(0.)),
                    blur_radius: gpui::px(0.),
                    spread_radius: gpui::px(1.5),
                    inset: true,
                }])
            })
    }
}

impl<E: StatefulInteractiveElement + Styled + FluentBuilder> SelectableSurface for E {}
