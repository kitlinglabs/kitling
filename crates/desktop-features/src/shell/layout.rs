use gpui::{AnyElement, Hsla, Role, div, prelude::*, px};
use gpui_component::{ActiveTheme as _, TitleBar};

use desktop_ui::tokens::WINDOW_TOOLBAR_HEIGHT;

/// Application-shell slots for the native macOS window shape: a full-height sidebar column
/// whose top strip holds the traffic lights, beside a content column whose titlebar is the
/// content's own toolbar.
pub struct DesktopShellOptions {
    pub sidebar: AnyElement,
    /// Whether the sidebar takes width; a collapsed sidebar hands the traffic lights to the
    /// content titlebar.
    pub sidebar_visible: bool,
    pub sidebar_background: Hsla,
    pub content: AnyElement,
    pub content_background: Hsla,
    /// The titlebar controls, placed after the traffic lights: in the sidebar's strip while the
    /// sidebar is visible, in the content titlebar otherwise.
    pub titlebar_controls: AnyElement,
    /// A hairline under the content titlebar, for routes whose content has no toolbar of its
    /// own to continue the titlebar.
    pub titlebar_divider: bool,
    /// The content's own toolbars meet the window's top edge and drag the window, so the content
    /// column has no titlebar while the sidebar holds the window controls.
    pub content_draws_titlebar: bool,
}

pub fn desktop_shell(options: DesktopShellOptions, cx: &gpui::App) -> gpui::Stateful<gpui::Div> {
    let (strip_controls, content_controls) = if options.sidebar_visible {
        (Some(options.titlebar_controls), None)
    } else {
        (None, Some(options.titlebar_controls))
    };
    div()
        .id("application-shell")
        .role(Role::Group)
        .aria_label("Kitling window")
        .flex()
        .flex_1()
        .min_h_0()
        .h_full()
        .relative()
        .child(sidebar_column(
            options.sidebar,
            options.sidebar_visible,
            options.sidebar_background,
            strip_controls,
            cx,
        ))
        .child(
            div()
                .id("route-content")
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(options.content_background)
                .when(
                    !(options.content_draws_titlebar && options.sidebar_visible),
                    |column| {
                        column.child(content_titlebar(
                            content_controls,
                            options.content_background,
                            options.sidebar_visible,
                            options.titlebar_divider,
                            cx,
                        ))
                    },
                )
                .child(
                    div()
                        .id("route-body")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .child(options.content),
                ),
        )
}

/// The sidebar runs the full window height, so its surface reaches the traffic lights and its
/// divider meets the window's top edge, as in Finder and Notes. The strip above the sidebar is a
/// `TitleBar`, so it drags and zooms the window like the rest of the titlebar.
fn sidebar_column(
    sidebar: AnyElement,
    visible: bool,
    background: Hsla,
    accessory: Option<AnyElement>,
    cx: &gpui::App,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("sidebar-column")
        .flex()
        .flex_col()
        .flex_none()
        .h_full()
        .when(visible, |column| {
            column
                .bg(background)
                .border_r_1()
                .border_color(cx.theme().sidebar_border)
                .child(
                    TitleBar::new()
                        .h(px(WINDOW_TOOLBAR_HEIGHT))
                        .bg(gpui::transparent_black())
                        .border_0()
                        .pr_2()
                        .child(
                            div()
                                .id("sidebar-titlebar")
                                .flex()
                                .flex_1()
                                .h_full()
                                .items_center()
                                .justify_start()
                                .children(accessory),
                        ),
                )
        })
        .child(div().flex_1().min_h_0().child(sidebar))
}

/// The content column's titlebar is the content's toolbar, painted with the content surface so
/// the two read as one. With the sidebar hidden it keeps `TitleBar`'s traffic-light inset;
/// beside the sidebar the traffic lights sit over the sidebar, so it starts at the content edge.
fn content_titlebar(
    accessory: Option<AnyElement>,
    background: Hsla,
    sidebar_visible: bool,
    divider: bool,
    cx: &gpui::App,
) -> TitleBar {
    TitleBar::new()
        .h(px(WINDOW_TOOLBAR_HEIGHT))
        .w_full()
        .bg(background)
        .border_0()
        .when(divider, |title_bar| {
            title_bar
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
        })
        .when(sidebar_visible, gpui::Styled::pl_3)
        .children(accessory)
}

/// The height of a macOS traffic-light button.
const TRAFFIC_LIGHT_HEIGHT: gpui::Pixels = px(14.);

/// The window's titlebar options: the component's, with the traffic lights centred on Kitling's
/// top row.
pub fn window_titlebar_options() -> gpui::TitlebarOptions {
    gpui::TitlebarOptions {
        traffic_light_position: Some(gpui::point(
            px(14.),
            (px(WINDOW_TOOLBAR_HEIGHT) - TRAFFIC_LIGHT_HEIGHT) / 2.,
        )),
        ..TitleBar::title_bar_options()
    }
}

#[cfg(test)]
mod titlebar_geometry_tests {
    /// The traffic lights are centred on Kitling's top row, which is taller than the
    /// component's titlebar.
    #[test]
    fn traffic_lights_are_centred_on_the_top_row() {
        let options = super::window_titlebar_options();
        let light = options
            .traffic_light_position
            .unwrap_or_else(|| panic!("the window places its traffic lights"));
        assert_eq!(
            light.y * 2. + super::TRAFFIC_LIGHT_HEIGHT,
            gpui::px(desktop_ui::tokens::WINDOW_TOOLBAR_HEIGHT)
        );
    }
}
