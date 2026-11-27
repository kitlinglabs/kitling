//! Window-level tests of the accessibility tree: cached views, focus, and
//! actions, with accessibility forced on (`Window::force_a11y_active_for_tests`).

use crate::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, StyleRefinement, Styled as _,
    TestAppContext, Window, WindowHandle, div, px,
};
use accesskit::{Action, ActionRequest, NodeId, Role, TreeId, TreeUpdate};
use std::{cell::Cell, collections::BTreeSet, rc::Rc};

/// A cached panel with one focusable, clickable button.
struct Panel {
    focus: FocusHandle,
    renders: Rc<Cell<usize>>,
    clicks: Rc<Cell<usize>>,
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let clicks = self.clicks.clone();
        div().id("panel").role(Role::Group).size_full().child(
            div()
                .id("x")
                .role(Role::Button)
                .aria_label("X")
                .track_focus(&self.focus)
                .w(px(40.))
                .h(px(20.))
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
        )
    }
}

struct Shell {
    panel: Entity<Panel>,
    renders: Rc<Cell<usize>>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        div()
            .id("shell")
            .size_full()
            .child(self.panel.clone().cached(StyleRefinement::default().size_full()))
    }
}

struct Fixture {
    window: WindowHandle<Shell>,
    focus: FocusHandle,
    panel_renders: Rc<Cell<usize>>,
    shell_renders: Rc<Cell<usize>>,
    clicks: Rc<Cell<usize>>,
}

fn open_shell(cx: &mut TestAppContext) -> Fixture {
    let panel_renders = Rc::new(Cell::new(0));
    let shell_renders = Rc::new(Cell::new(0));
    let clicks = Rc::new(Cell::new(0));
    let mut focus = None;
    let window = cx.add_window(|window, cx| {
        window.force_a11y_active_for_tests(true);
        let handle = cx.focus_handle();
        focus = Some(handle.clone());
        Shell {
            panel: cx.new(|_| Panel {
                focus: handle,
                renders: panel_renders.clone(),
                clicks: clicks.clone(),
            }),
            renders: shell_renders.clone(),
        }
    });
    draw(&window, cx);
    Fixture {
        window,
        focus: focus.unwrap(),
        panel_renders,
        shell_renders,
        clicks,
    }
}

fn draw<V: 'static>(window: &WindowHandle<V>, cx: &mut TestAppContext) {
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
}

/// Notifies only the shell (the cached panel stays clean) and draws.
fn redraw_shell_only(fixture: &Fixture, cx: &mut TestAppContext) {
    fixture
        .window
        .update(cx, |_, _, cx| cx.notify())
        .unwrap();
    draw(&fixture.window, cx);
}

fn tree<V: 'static>(window: &WindowHandle<V>, cx: &mut TestAppContext) -> TreeUpdate {
    window
        .update(cx, |_, window, _| {
            window.last_a11y_tree().cloned().expect("a tree update")
        })
        .unwrap()
}

fn labelled(tree: &TreeUpdate, label: &str) -> NodeId {
    tree.nodes
        .iter()
        .find(|(_, node)| node.label() == Some(label))
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("no node labelled {label:?}"))
}

fn edges(tree: &TreeUpdate) -> BTreeSet<(u64, u64)> {
    tree.nodes
        .iter()
        .flat_map(|(id, node)| node.children().iter().map(move |child| (id.0, child.0)))
        .collect()
}

fn request(action: Action, target_node: NodeId) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node,
        data: None,
    }
}

fn dispatch<V: 'static>(window: &WindowHandle<V>, request: ActionRequest, cx: &mut TestAppContext) {
    window
        .update(cx, |_, window, cx| window.dispatch_a11y_action(request, cx))
        .unwrap();
    cx.run_until_parked();
}

/// A cached view that hits its cache keeps its nodes, their ids, and the
/// parent-child edges.
#[crate::test]
fn cached_view_replays_its_nodes_with_the_same_ids(cx: &mut TestAppContext) {
    let fixture = open_shell(cx);
    let before = tree(&fixture.window, cx);
    let button = labelled(&before, "X");
    let shell_renders = fixture.shell_renders.get();
    let panel_renders = fixture.panel_renders.get();

    redraw_shell_only(&fixture, cx);

    assert!(fixture.shell_renders.get() > shell_renders, "the shell drew again");
    assert_eq!(fixture.panel_renders.get(), panel_renders, "the panel hit its cache");
    let after = tree(&fixture.window, cx);
    assert_eq!(labelled(&after, "X"), button);
    let ids = |tree: &TreeUpdate| tree.nodes.iter().map(|(id, _)| id.0).collect::<BTreeSet<_>>();
    assert_eq!(ids(&after), ids(&before));
    assert_eq!(edges(&after), edges(&before));
    let debug = fixture
        .window
        .update(cx, |_, window, _| window.debug_a11y_tree_json().unwrap())
        .unwrap();
    let debug: serde_json::Value = serde_json::from_str(&debug).unwrap();
    assert_eq!(
        debug["nodes"][button.0.to_string()]["aria"]["label"],
        "X",
        "the debug dump is keyed by AccessKit id"
    );
}

/// Focus inside a cached view is still reported on its node after a replay.
#[crate::test]
fn cached_view_keeps_reporting_focus(cx: &mut TestAppContext) {
    let fixture = open_shell(cx);
    let focus = fixture.focus.clone();
    fixture
        .window
        .update(cx, |_, window, cx| window.focus(&focus, cx))
        .unwrap();
    draw(&fixture.window, cx);
    let renders = fixture.panel_renders.get();

    redraw_shell_only(&fixture, cx);

    assert_eq!(fixture.panel_renders.get(), renders, "the panel hit its cache");
    let after = tree(&fixture.window, cx);
    assert_eq!(after.focus, labelled(&after, "X"));
}

/// A replayed view's action listeners still run.
#[crate::test]
fn cached_view_still_handles_click(cx: &mut TestAppContext) {
    let fixture = open_shell(cx);
    redraw_shell_only(&fixture, cx);
    assert_eq!(fixture.panel_renders.get(), 1, "the panel hit its cache");
    let after = tree(&fixture.window, cx);
    let button = labelled(&after, "X");
    let node = &after.nodes.iter().find(|(id, _)| *id == button).unwrap().1;
    assert!(node.supports_action(Action::Click));

    dispatch(&fixture.window, request(Action::Click, button), cx);

    assert_eq!(fixture.clicks.get(), 1);
}

/// A text field whose focus handle sits on an inner element without a role.
struct Field {
    editor: FocusHandle,
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().id("root").size_full().child(
            div()
                .id("field")
                .role(Role::TextInput)
                .aria_label("Name")
                .w(px(100.))
                .h(px(20.))
                .child(
                    div()
                        .id("editor")
                        .track_focus(&self.editor)
                        .size_full(),
                ),
        )
    }
}

/// Focus on an element with no node is reported on its innermost ancestor
/// node, and that node's Focus action focuses the element.
#[crate::test]
fn focus_without_a_node_is_reported_on_the_ancestor(cx: &mut TestAppContext) {
    let mut editor = None;
    let window = cx.add_window(|window, cx| {
        window.force_a11y_active_for_tests(true);
        let handle = cx.focus_handle();
        editor = Some(handle.clone());
        Field { editor: handle }
    });
    let editor = editor.unwrap();
    draw(&window, cx);
    let field = labelled(&tree(&window, cx), "Name");

    dispatch(&window, request(Action::Focus, field), cx);
    draw(&window, cx);

    let focused = window
        .update(cx, |_, window, _| editor.is_focused(window))
        .unwrap();
    assert!(focused, "the Focus action reached the inner editor");
    assert_eq!(tree(&window, cx).focus, field);
}

/// A button scrolled out of its container's clip.
struct Scroller {
    clicks: Rc<Cell<usize>>,
    backdrop_clicks: Rc<Cell<usize>>,
}

impl Render for Scroller {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.clicks.clone();
        let backdrop_clicks = self.backdrop_clicks.clone();
        div()
            .id("backdrop")
            .size_full()
            .on_click(move |_, _, _| backdrop_clicks.set(backdrop_clicks.get() + 1))
            .child(
                div()
                    .id("scroll")
                    .role(Role::ScrollView)
                    .overflow_y_scroll()
                    .w(px(100.))
                    .h(px(50.))
                    .child(div().w_full().h(px(500.)))
                    .child(
                        div()
                            .id("far")
                            .role(Role::Button)
                            .aria_label("Far")
                            .w(px(40.))
                            .h(px(20.))
                            .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                    ),
            )
    }
}

/// Click on a control outside its clip calls its click listener directly:
/// nothing drawn at its center is clicked, and the mouse does not move.
#[crate::test]
fn click_reaches_a_control_scrolled_out_of_view(cx: &mut TestAppContext) {
    let clicks = Rc::new(Cell::new(0));
    let backdrop_clicks = Rc::new(Cell::new(0));
    let window = cx.add_window(|window, _| {
        window.force_a11y_active_for_tests(true);
        Scroller {
            clicks: clicks.clone(),
            backdrop_clicks: backdrop_clicks.clone(),
        }
    });
    draw(&window, cx);
    let far = labelled(&tree(&window, cx), "Far");
    let mouse_before = window
        .update(cx, |_, window, _| window.mouse_position())
        .unwrap();

    dispatch(&window, request(Action::Click, far), cx);

    assert_eq!(clicks.get(), 1);
    assert_eq!(backdrop_clicks.get(), 0);
    let mouse_after = window
        .update(cx, |_, window, _| window.mouse_position())
        .unwrap();
    assert_eq!(mouse_after, mouse_before);
}

/// `aria_has_popup` is written to the node.
#[crate::test]
fn has_popup_is_written_to_the_node(cx: &mut TestAppContext) {
    struct Trigger;
    impl Render for Trigger {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("trigger")
                .role(Role::Button)
                .aria_label("Filters")
                .aria_has_popup(accesskit::HasPopup::Menu)
                .aria_expanded(false)
                .w(px(40.))
                .h(px(20.))
        }
    }
    let window = cx.add_window(|window, _| {
        window.force_a11y_active_for_tests(true);
        Trigger
    });
    draw(&window, cx);
    let tree = tree(&window, cx);
    let trigger = labelled(&tree, "Filters");
    let node = &tree.nodes.iter().find(|(id, _)| *id == trigger).unwrap().1;
    assert_eq!(node.has_popup(), Some(accesskit::HasPopup::Menu));
    assert_eq!(node.is_expanded(), Some(false));
}
