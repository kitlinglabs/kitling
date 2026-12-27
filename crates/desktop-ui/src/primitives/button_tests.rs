use super::*;
use crate::{press, rendered_node};

#[allow(clippy::derive_partial_eq_without_eq)] // `actions!` derives `PartialEq` only.
mod test_actions {
    gpui::actions!(button_tests, [OpenSelected]);
}
use gpui::{Context, IntoElement, KeyBinding, Render, Role, Window, div};
use gpui_component::{
    IconName,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use std::{cell::Cell, rc::Rc};
use test_actions::OpenSelected;

struct ListHarness {
    activations: Rc<Cell<usize>>,
}

impl Render for ListHarness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let activations = self.activations.clone();
        div()
            .key_context("List")
            .on_action(|_: &OpenSelected, _, _| {
                panic!("Enter on a focused icon button reached the list binding");
            })
            .tab_group()
            .child(
                icon_button("clear", "Clear search", IconName::Close, cx)
                    .on_click(move |_, _, _| activations.set(activations.get() + 1)),
            )
    }
}

#[gpui::test]
fn icon_button_is_a_named_focusable_button_activated_by_enter_and_space(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        init(cx);
        cx.bind_keys([KeyBinding::new("enter", OpenSelected, Some("List"))]);
    });
    let activations = Rc::new(Cell::new(0));
    let (_, cx) = cx.add_window_view({
        let activations = activations.clone();
        move |_, _| ListHarness { activations }
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.focus_next(cx);
        window.draw(cx).clear(cx);
    });

    let node = cx.update(|window, _| rendered_node(window, "clear"));
    assert_eq!(node.role(), Some(Role::Button));
    assert_eq!(node.label(), Some("Clear search"));
    assert_eq!(node.focused(), Some(true));

    press(cx, "enter");
    assert_eq!(activations.get(), 1);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    press(cx, "space");
    assert_eq!(activations.get(), 2);
}

struct BoundPage {
    activations: Rc<Cell<usize>>,
}

impl Render for BoundPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = || {
            let activations = self.activations.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, _: &mut App| {
                activations.set(activations.get() + 1);
            }
        };
        div()
            .key_context("Page")
            .on_action(|_: &OpenSelected, _, _| {
                panic!("the key pressed on a focused button reached the page binding");
            })
            .tab_group()
            .child(
                button("button", ButtonRole::Neutral)
                    .label("Stop")
                    .on_click(count()),
            )
            .child(
                toolbar_button("toolbar", cx)
                    .label("Back")
                    .on_click(count()),
            )
            .child(external_link("link", "Guide", "https://kitling.app").on_click(count()))
            .child(tag_button("tag").label("review").on_click(count()))
    }
}

#[gpui::test]
fn every_kitling_button_is_pressed_by_keys_its_page_binds(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        init(cx);
        cx.bind_keys(
            ["enter", "space"].map(|key| KeyBinding::new(key, OpenSelected, Some("Page"))),
        );
    });
    let activations = Rc::new(Cell::new(0));
    let (_, cx) = cx.add_window_view({
        let activations = activations.clone();
        move |_, _| BoundPage { activations }
    });
    for (index, id) in ["button", "toolbar", "link", "tag"].into_iter().enumerate() {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
            assert_eq!(rendered_node(window, id).focused(), Some(true));
        });
        press(cx, "enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        press(cx, "space");
        assert_eq!(activations.get(), 2 * (index + 1), "{id}");
    }
}

struct DisclosureHarness {
    open: bool,
}

impl Render for DisclosureHarness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().child(
            disclosure_button("kept", "1 kept as yours", self.open, cx).on_click(cx.listener(
                |this, _, _, cx| {
                    this.open = !this.open;
                    cx.notify();
                },
            )),
        )
    }
}

#[gpui::test]
fn disclosure_button_is_a_button_named_by_its_label_that_reports_its_expanded_state(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        init(cx);
    });
    let (_, cx) = cx.add_window_view(|_, _| DisclosureHarness { open: false });
    let node = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        rendered_node(window, "kept")
    });
    assert_eq!(node.role(), Some(Role::Button));
    assert_eq!(node.label(), Some("1 kept as yours"));
    assert_eq!(node.expanded(), Some(false));

    cx.simulate_click(node.bounds().center(), gpui::Modifiers::default());
    let node = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        rendered_node(window, "kept")
    });
    assert_eq!(node.expanded(), Some(true), "a click opens it");

    cx.update(|window, cx| {
        window.focus_next(cx);
        window.draw(cx).clear(cx);
    });
    press(cx, "enter");
    let node = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        rendered_node(window, "kept")
    });
    assert_eq!(node.expanded(), Some(false), "Enter closes it");
}

struct DestinationHarness;

impl Render for DestinationHarness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .child(quiet_open_button("members", "3 skills", cx))
            .child(external_link(
                "notes",
                "Read all changes",
                "https://kitling.app/changes",
            ))
    }
}

#[gpui::test]
fn only_an_external_link_reads_as_a_link(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|_, _| DestinationHarness);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let open = rendered_node(window, "members");
        assert_eq!(open.role(), Some(Role::Button));
        assert_eq!(open.label(), Some("3 skills"));
        let link = rendered_node(window, "notes");
        assert_eq!(link.role(), Some(Role::Link));
        assert_eq!(
            link.label(),
            Some("Read all changes, opens in your browser")
        );
    });
}

/// Upgrade canary for the pinned gpui-component `DropdownMenu`, whose keyboard contract
/// Kitling's create menus rely on: Enter and Space open it, and dismissal restores trigger
/// focus. It tests no Kitling code; a failure means the upgrade changed that contract.
struct MenuHarness {
    builds: Rc<Cell<usize>>,
}

impl Render for MenuHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let builds = self.builds.clone();
        div()
            .tab_group()
            .child(
                Button::new("create")
                    .label("Create")
                    .dropdown_menu(move |menu, _, _| {
                        builds.set(builds.get() + 1);
                        menu.item(PopupMenuItem::new("New skill"))
                    }),
            )
    }
}

#[gpui::test]
fn upstream_canary_dropdown_menu_keyboard_contract(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let builds = Rc::new(Cell::new(0));
    let (_, cx) = cx.add_window_view({
        let builds = builds.clone();
        move |_, _| MenuHarness { builds }
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.focus_next(cx);
        window.draw(cx).clear(cx);
    });
    let trigger_focus = cx.update(|window, cx| window.focused(cx));
    assert!(trigger_focus.is_some());
    for (index, key) in ["enter", "space"].into_iter().enumerate() {
        press(cx, key);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(builds.get(), index + 1);
        let menu = cx.update(|window, _| rendered_node(window, "popup-menu"));
        assert_eq!(menu.role(), Some(Role::Menu), "{key} opens the menu");
        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.update(|window, cx| window.focused(cx)), trigger_focus);
    }
    cx.simulate_click(
        gpui::point(gpui::px(10.), gpui::px(10.)),
        gpui::Modifiers::default(),
    );
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(builds.get(), 3);
}

struct SidebarButtonsHarness {
    footer_clicks: Rc<Cell<usize>>,
    row_clicks: Rc<Cell<usize>>,
}

impl Render for SidebarButtonsHarness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let footer_clicks = self.footer_clicks.clone();
        let row_clicks = self.row_clicks.clone();
        div()
            .tab_group()
            .child(
                sidebar_icon_button("sidebar-settings", "Settings", IconName::Settings, cx)
                    .on_click(move |_, _, _| footer_clicks.set(footer_clicks.get() + 1)),
            )
            .child(
                sidebar_row_icon_button("sidebar-dismiss", "Don't suggest", IconName::Close, cx)
                    .on_click(move |_, _, _| row_clicks.set(row_clicks.get() + 1)),
            )
    }
}

#[gpui::test]
fn sidebar_icon_buttons_preserve_keyboard_contract_and_compact_row_geometry(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        init(cx);
    });
    let footer_clicks = Rc::new(Cell::new(0));
    let row_clicks = Rc::new(Cell::new(0));
    let (_, cx) = cx.add_window_view({
        let footer_clicks = footer_clicks.clone();
        let row_clicks = row_clicks.clone();
        move |_, _| SidebarButtonsHarness {
            footer_clicks,
            row_clicks,
        }
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.focus_next(cx);
        window.draw(cx).clear(cx);
    });

    let footer = cx.update(|window, _| rendered_node(window, "sidebar-settings"));
    assert_eq!(footer.role(), Some(Role::Button));
    assert_eq!(footer.label(), Some("Settings"));
    assert_eq!(footer.bounds().size.height, px(CONTROL_HEIGHT));
    press(cx, "enter");
    assert_eq!(footer_clicks.get(), 1);

    cx.update(|window, cx| {
        window.focus_next(cx);
        window.draw(cx).clear(cx);
    });
    let row = cx.update(|window, _| rendered_node(window, "sidebar-dismiss"));
    assert_eq!(row.role(), Some(Role::Button));
    assert_eq!(row.label(), Some("Don't suggest"));
    assert_eq!(row.bounds().size.width, px(20.));
    assert_eq!(row.bounds().size.height, px(20.));
    press(cx, "space");
    assert_eq!(row_clicks.get(), 1);
}
