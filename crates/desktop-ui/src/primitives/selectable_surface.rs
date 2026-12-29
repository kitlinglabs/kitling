use gpui::{App, BoxShadow, StatefulInteractiveElement, Styled, point, prelude::FluentBuilder, px};
use gpui_component::ActiveTheme as _;

/// The band inside a surface or list row that marks keyboard focus. Inset, so it is not cut by
/// the list around it, and a translucent fill never shows a shadow through it.
#[must_use]
pub fn focus_band(cx: &App) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: cx.theme().ring,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(1.5),
        inset: true,
    }]
}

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
            // `ring`, and focus must still read apart from selection.
            .focus_visible(|style| style.border_color(theme.ring).shadow(focus_band(cx)))
    }
}

impl<E: StatefulInteractiveElement + Styled + FluentBuilder> SelectableSurface for E {}
