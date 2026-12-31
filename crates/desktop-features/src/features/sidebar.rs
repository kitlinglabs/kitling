use gpui::{
    App, ElementId, Hsla, IntoElement, Pixels, Role, SharedString, Stateful, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme,
    sidebar::{SidebarGroup, SidebarMenu, SidebarMenuItem},
};
use gpui_updater::UpdateStatus;

/// The Prompts navigation icon, a Kitling-owned SVG asset outside the gpui-component icon
/// catalog; render it with `Icon::empty().path(PROMPTS_ICON_PATH)`.
pub const PROMPTS_ICON_PATH: &str = "ui/message-square-text.svg";
/// The Usage navigation icon, a Kitling-owned chart SVG; gpui-component's catalog has no chart.
pub const USAGE_ICON_PATH: &str = "ui/chart-column.svg";
pub const EVALS_ICON_PATH: &str = "ui/flask-conical.svg";
/// gpui-component's catalog has no pause glyph.
pub const PAUSE_ICON_PATH: &str = "ui/pause.svg";
pub const QUEUED_ICON_PATH: &str = "ui/clock.svg";

/// Vibrancy-safe secondary ink for sidebar metadata, counts, and muted rows.
///
/// Translucent `sidebar_foreground` blends cleanly over native macOS glass and holds WCAG AA
/// contrast when bright or dark windows sit behind the sidebar.
pub fn sidebar_muted_foreground(cx: &App) -> Hsla {
    cx.theme().sidebar_foreground.opacity(0.72)
}

/// Small trailing dot for sidebar rows that need attention or hold a pending update.
#[must_use]
pub fn attention_dot(color: Hsla) -> gpui::Div {
    div().size_2().rounded_full().bg(color)
}

const COUNT_TEXT_SIZE: f32 = 10.;

/// Small trailing count of what waits for a decision: quieter than [`attention_dot`], which says
/// something is wrong.
#[must_use]
pub fn waiting_count(count: usize, cx: &App) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(14.))
        .min_w(px(14.))
        .px(px(3.))
        .rounded_full()
        .bg(cx.theme().secondary)
        .text_color(cx.theme().secondary_foreground)
        .text_size(px(COUNT_TEXT_SIZE))
        .line_height(gpui::relative(1.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .child(if count > 9 {
            "9+".to_owned()
        } else {
            count.to_string()
        })
}

/// Accessible suffix for a pending app update on navigation items.
#[must_use]
pub const fn update_pending_label(status: &UpdateStatus) -> Option<&'static str> {
    match status {
        UpdateStatus::Available(_) => Some("update available"),
        UpdateStatus::Staged(_) => Some("restart to finish updating"),
        _ => None,
    }
}

/// Subtle `1px` specular rim for the active sidebar pill so selection holds its edge across
/// uneven behind-window layers.
pub fn sidebar_active_pill_border(cx: &App) -> Hsla {
    cx.theme()
        .sidebar_foreground
        .opacity(if cx.theme().mode.is_dark() {
            0.16
        } else {
            0.10
        })
}

/// Builds a [`SidebarMenuItem`] with a constant `1px` border box (transparent at rest,
/// specular rim when active) so selection carries crisp definition with zero layout shift.
pub fn sidebar_menu_item(
    label: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> SidebarMenuItem {
    let border = if active {
        sidebar_active_pill_border(cx)
    } else {
        gpui::transparent_black()
    };
    SidebarMenuItem::new(label)
        .active(active)
        .border_1()
        .border_color(border)
}

pub fn sidebar_section(
    name: impl Into<SharedString>,
    items: impl IntoIterator<Item = SidebarMenuItem>,
) -> SidebarGroup<SidebarMenu> {
    SidebarGroup::new(name)
        .show_label(false)
        .child(SidebarMenu::new().gap_1p5().children(items))
}

pub fn sidebar_divided_section(
    name: impl Into<SharedString>,
    items: impl IntoIterator<Item = SidebarMenuItem>,
    cx: &App,
) -> SidebarGroup<SidebarMenu> {
    SidebarGroup::new(name).show_label(false).child(
        SidebarMenu::new()
            .gap_1p5()
            .mt_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().sidebar_border.opacity(0.75))
            .children(items),
    )
}

pub fn sidebar_bottom_divided_section(
    name: impl Into<SharedString>,
    items: impl IntoIterator<Item = SidebarMenuItem>,
    cx: &App,
) -> SidebarGroup<SidebarMenu> {
    SidebarGroup::new(name).show_label(false).child(
        SidebarMenu::new()
            .gap_1p5()
            .pb_2()
            .mb_1()
            .border_b_1()
            .border_color(cx.theme().sidebar_border.opacity(0.75))
            .children(items),
    )
}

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
    fn sidebar_icons_are_app_assets_painted_in_the_text_color() {
        crate::assert_theme_aware_icon(PROMPTS_ICON_PATH);
        crate::assert_theme_aware_icon(USAGE_ICON_PATH);
    }
}
