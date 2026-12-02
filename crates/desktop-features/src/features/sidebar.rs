use gpui::{
    App, ElementId, Hsla, IntoElement, Pixels, Role, SharedString, Stateful, div, prelude::*,
};
use gpui_component::{
    ActiveTheme,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    sidebar::{SidebarGroup, SidebarMenu, SidebarMenuItem},
};

use desktop_ui::primitives::button::toolbar_button;

/// The Prompts navigation icon, a Kitling-owned SVG asset outside the gpui-component icon
/// catalog; render it with `Icon::empty().path(PROMPTS_ICON_PATH)`.
pub const PROMPTS_ICON_PATH: &str = "ui/message-square-text.svg";
/// The Usage navigation icon, a Kitling-owned chart SVG; gpui-component's catalog has no chart.
pub const USAGE_ICON_PATH: &str = "ui/chart-column.svg";
/// The Evals route's icon: a flask, as in the Usage wireframe's sidebar.
pub const EVALS_ICON_PATH: &str = "ui/flask-conical.svg";
/// A paused eval run's glyph (E7, E8): gpui-component's catalog has no pause.
pub const PAUSE_ICON_PATH: &str = "ui/pause.svg";
/// A queued eval run's glyph: it waits its turn, so neither a spinner nor a pause; the
/// catalog has no clock.
pub const QUEUED_ICON_PATH: &str = "ui/clock.svg";

/// A borderless sidebar row that opens a menu, such as the workspace switcher.
///
/// It is transparent at rest and filled like a sidebar item on hover, so it reads as part of the
/// sidebar rather than as a form control.
pub fn sidebar_menu_button(id: impl Into<ElementId>, cx: &App) -> Button {
    let theme = cx.theme();
    toolbar_button(id, cx).custom(
        ButtonCustomVariant::new(cx)
            .color(theme.transparent)
            .foreground(theme.sidebar_foreground)
            .hover(theme.sidebar_accent)
            .active(theme.sidebar_accent),
    )
}

/// A sidebar section without a visible heading; `name` still names the group for
/// accessibility clients. Kitling's items sit 6px apart.
pub fn sidebar_section(
    name: impl Into<SharedString>,
    items: impl IntoIterator<Item = SidebarMenuItem>,
) -> SidebarGroup<SidebarMenu> {
    SidebarGroup::new(name)
        .show_label(false)
        .child(SidebarMenu::new().gap_1p5().children(items))
}

/// A sidebar section without a visible heading, set apart from the section above it by a
/// hairline, for destinations of another kind than the Library's.
pub fn sidebar_divided_section(
    name: impl Into<SharedString>,
    items: impl IntoIterator<Item = SidebarMenuItem>,
    cx: &App,
) -> SidebarGroup<SidebarMenu> {
    SidebarGroup::new(name).show_label(false).child(
        SidebarMenu::new()
            .gap_1p5()
            .mt_3()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().sidebar_border)
            .children(items),
    )
}

/// A sidebar section with a visible heading, for a group that needs naming (such as the AI harnesses
/// list); items sit 6px apart like `sidebar_section`.
pub fn sidebar_labeled_section(
    name: impl Into<SharedString>,
    items: impl IntoIterator<Item = SidebarMenuItem>,
) -> SidebarGroup<SidebarMenu> {
    SidebarGroup::new(name).child(SidebarMenu::new().gap_1p5().children(items))
}

/// Keeps Kitling's native macOS sidebar geometry around a gpui-component sidebar.
///
/// The frame releases its layout width when the wrapped sidebar is off-canvas; the
/// shell's sidebar column owns the divider, so it runs the full window height. `name` names the
/// navigation landmark for accessibility clients.
pub fn sidebar_frame(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    width: Pixels,
    background: Hsla,
    child: impl IntoElement,
    cx: &App,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Navigation)
        .aria_label(name.into())
        .w(width)
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .bg(background)
        .text_color(cx.theme().sidebar_foreground)
        .when(width.as_f32() > 0., |this| this.child(child))
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_ui::{press, rendered_node};
    use gpui::{Context, Render, Window};
    use gpui_component::{Icon, sidebar::SidebarItem as _};
    use std::{cell::Cell, rc::Rc};

    struct ItemHarness {
        clicks: Rc<Cell<usize>>,
    }

    impl Render for ItemHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            div().tab_group().w(gpui::px(220.)).child(
                sidebar_section(
                    "Navigation",
                    [SidebarMenuItem::new("Prompts")
                        .id("primary-nav-prompts")
                        .icon(Icon::empty().path(PROMPTS_ICON_PATH))
                        .accessibility_label("Prompts, current page")
                        .active(true)
                        .on_click(move |_, _, _| clicks.set(clicks.get() + 1))],
                )
                .render("primary-navigation-main", window, cx),
            )
        }
    }

    #[gpui::test]
    fn sidebar_item_is_a_named_selected_tree_item_activated_by_enter_space_and_pointer(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let clicks = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let clicks = clicks.clone();
            move |_, _| ItemHarness { clicks }
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });

        cx.update(|window, _| {
            let group = rendered_node(window, "primary-navigation-main");
            assert_eq!(group.role(), Some(Role::Group));
            assert_eq!(group.label(), Some("Navigation"));
            let item = gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| {
                    node.path().ends_with(&[
                        ElementId::from("primary-nav-prompts"),
                        ElementId::from("sidebar-item"),
                    ])
                })
                .unwrap_or_else(|| panic!("the sidebar item was not rendered"));
            assert_eq!(item.role(), Some(Role::TreeItem));
            assert_eq!(item.label(), Some("Prompts, current page"));
            assert_eq!(item.selected(), Some(true));
            assert_eq!(item.focused(), Some(true), "the item is a Tab stop");
        });

        press(cx, "enter");
        press(cx, "space");
        assert_eq!(clicks.get(), 2);

        cx.simulate_click(
            gpui::point(gpui::px(10.), gpui::px(10.)),
            gpui::Modifiers::default(),
        );
        assert_eq!(clicks.get(), 3);
    }

    #[test]
    fn sidebar_icons_are_theme_aware_embedded_svgs() {
        assert!(crate::app_asset_exists(PROMPTS_ICON_PATH));
        assert!(crate::app_asset_exists(USAGE_ICON_PATH));
    }
}
