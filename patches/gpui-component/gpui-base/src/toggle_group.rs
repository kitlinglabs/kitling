use gpui::{
    AnyElement, App, Axis, Div, ElementId, InteractiveElement, Interactivity, IntoElement,
    ParentElement, RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement,
    StyleRefinement, Styled, Window, accesskit, div, prelude::FluentBuilder as _,
};
use smallvec::SmallVec;

use crate::{RovingFocus, StyledExt as _, TestSupportExt as _, Toggle};

/// An unstyled container for a set of toggle elements.
///
/// Toggles added with [`ToggleGroup::toggle`] share a single Tab stop, the
/// first enabled toggle. The arrow keys of the group's axis, Home, and End move
/// focus between the enabled toggles without changing them.
#[derive(IntoElement)]
pub struct ToggleGroup {
    id: ElementId,
    base: Stateful<Div>,
    style: StyleRefinement,
    axis: Axis,
    accessibility_label: Option<SharedString>,
    children: SmallVec<[AnyElement; 4]>,
    toggles: Vec<Toggle>,
}

impl ToggleGroup {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            base: div().id(id.clone()),
            id,
            style: StyleRefinement::default(),
            axis: Axis::Horizontal,
            accessibility_label: None,
            children: SmallVec::new(),
            toggles: Vec::new(),
        }
    }

    /// Sets the semantic axis of the group.
    pub fn axis(mut self, axis: Axis) -> Self {
        self.axis = axis;
        self
    }

    /// Sets the group name exposed to accessibility clients.
    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Adds a toggle that takes part in the group's keyboard navigation.
    ///
    /// Toggles are rendered after any other children, in the order added. The
    /// group owns their focus handles and Tab stop.
    pub fn toggle(mut self, toggle: Toggle) -> Self {
        self.toggles.push(toggle);
        self
    }

    /// Adds several toggles that take part in the group's keyboard navigation.
    ///
    /// See [`ToggleGroup::toggle`].
    pub fn toggles(mut self, toggles: impl IntoIterator<Item = Toggle>) -> Self {
        self.toggles.extend(toggles);
        self
    }
}

impl Styled for ToggleGroup {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for ToggleGroup {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl InteractiveElement for ToggleGroup {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for ToggleGroup {}

impl RenderOnce for ToggleGroup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let roving = RovingFocus::new(
            (self.id, "roving-focus"),
            Some(self.axis),
            self.toggles.iter().map(|toggle| toggle.disabled).collect(),
            window,
            cx,
        );
        let tab_stop = roving.tab_stop(None);
        let toggles = self
            .toggles
            .into_iter()
            .enumerate()
            .map(|(ix, toggle)| {
                toggle
                    .track_focus(roving.focus_handle(ix))
                    .tab_stop(tab_stop == Some(ix))
            })
            .collect::<Vec<_>>();

        self.base
            .test_support()
            .role(Role::Toolbar)
            .aria_orientation(match self.axis {
                Axis::Horizontal => accesskit::Orientation::Horizontal,
                Axis::Vertical => accesskit::Orientation::Vertical,
            })
            .when_some(self.accessibility_label, |this, label| {
                this.aria_label(label)
            })
            .when(!toggles.is_empty(), |this| {
                this.on_key_down(move |event, window, cx| {
                    if let Some(target) = roving.target(&event.keystroke, window) {
                        cx.stop_propagation();
                        roving.focus_handle(target).focus(window, cx);
                    }
                })
            })
            .children(self.children)
            .children(toggles)
            .refine_style(&self.style)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    use gpui::{Context, Element as _, Render, TestAppContext, px};

    struct Harness {
        changes: Rc<Cell<usize>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().tab_group().child(
                ToggleGroup::new("formatting").toggles((0..3usize).map(|ix| {
                    let changes = self.changes.clone();
                    Toggle::new(("formatting-toggle", ix))
                        .size(px(20.))
                        .on_change(move |_, _, _, _| changes.set(changes.get() + 1))
                })),
            )
        }
    }

    #[gpui::test]
    fn arrows_move_focus_without_toggling(cx: &mut TestAppContext) {
        let changes = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let changes = changes.clone();
            move |_, _| Harness { changes }
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        let first = cx.update(|window, cx| window.focused(cx));
        assert!(first.is_some());

        cx.simulate_keystrokes("right");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let second = cx.update(|window, cx| window.focused(cx));
        assert!(second.is_some() && second != first);

        // Up and Down belong to a vertical toolbar.
        cx.simulate_keystrokes("down");
        assert_eq!(cx.update(|window, cx| window.focused(cx)), second);

        cx.simulate_keystrokes("home");
        assert_eq!(cx.update(|window, cx| window.focused(cx)), first);
        cx.simulate_keystrokes("left");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let space = gpui::Keystroke::parse("space").unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: space.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke: space });
        assert_eq!(changes.get(), 1, "only Space toggles");
    }

    struct Probe(Rc<RefCell<Option<(Option<Role>, Option<String>)>>>);

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let element = ToggleGroup::new("formatting")
                .accessibility_label("Text formatting")
                .render(window, cx)
                .into_element();
            let mut node = accesskit::Node::new(Role::Unknown);
            element.write_a11y_info(&mut node);
            *self.0.borrow_mut() = Some((element.a11y_role(), node.label().map(Into::into)));
            element
        }
    }

    #[gpui::test]
    fn the_group_exposes_its_role_and_name(cx: &mut TestAppContext) {
        let facts = Rc::new(RefCell::new(None));
        let (_, cx) = cx.add_window_view({
            let facts = facts.clone();
            move |_, _| Probe(facts)
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            facts.borrow_mut().take(),
            Some((Some(Role::Toolbar), Some("Text formatting".to_owned())))
        );
    }
}
