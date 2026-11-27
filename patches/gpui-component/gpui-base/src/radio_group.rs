use gpui::{
    AnyElement, App, Axis, ClickEvent, Div, ElementId, InteractiveElement, Interactivity,
    IntoElement, ParentElement, RenderOnce, Role, SharedString, Stateful,
    StatefulInteractiveElement, StyleRefinement, Styled, Window, accesskit, div,
    prelude::FluentBuilder as _,
};
use smallvec::SmallVec;

use crate::{Radio, RovingFocus, StyledExt as _, TestSupportExt as _};

/// An unstyled container for a set of radio elements.
///
/// Radios added with [`RadioGroup::radio`] share a single Tab stop: the checked
/// radio, or the first enabled one. The arrow keys, Home, and End move focus to
/// another enabled radio and request its selection.
#[derive(IntoElement)]
pub struct RadioGroup {
    id: ElementId,
    base: Stateful<Div>,
    style: StyleRefinement,
    axis: Axis,
    accessibility_label: Option<SharedString>,
    children: SmallVec<[AnyElement; 4]>,
    radios: Vec<Radio>,
}

impl RadioGroup {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            base: div().id(id.clone()),
            id,
            style: StyleRefinement::default(),
            axis: Axis::Vertical,
            accessibility_label: None,
            children: SmallVec::new(),
            radios: Vec::new(),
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

    /// Adds a radio that takes part in the group's keyboard navigation.
    ///
    /// Radios are rendered after any other children, in the order added. The
    /// group owns their focus handles, Tab stop, and position in the set.
    pub fn radio(mut self, radio: Radio) -> Self {
        self.radios.push(radio);
        self
    }

    /// Adds several radios that take part in the group's keyboard navigation.
    ///
    /// See [`RadioGroup::radio`].
    pub fn radios(mut self, radios: impl IntoIterator<Item = Radio>) -> Self {
        self.radios.extend(radios);
        self
    }
}

impl Styled for RadioGroup {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for RadioGroup {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl InteractiveElement for RadioGroup {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for RadioGroup {}

impl RenderOnce for RadioGroup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let roving = RovingFocus::new(
            (self.id, "roving-focus"),
            None,
            self.radios.iter().map(|radio| radio.disabled).collect(),
            window,
            cx,
        );
        let tab_stop = roving.tab_stop(self.radios.iter().position(|radio| radio.checked));
        let size = self.radios.len();
        let radios = self
            .radios
            .into_iter()
            .enumerate()
            .map(|(ix, radio)| {
                let position_unset = radio.position_in_set.is_none();
                radio
                    .track_focus(roving.focus_handle(ix))
                    .tab_stop(tab_stop == Some(ix))
                    .when(position_unset, |radio| radio.set_position(ix + 1, size))
            })
            .collect::<Vec<_>>();
        let selectors = radios
            .iter()
            .map(|radio| (!radio.checked).then(|| radio.on_change.clone()).flatten())
            .collect::<Vec<_>>();

        self.base
            .test_support()
            .role(Role::RadioGroup)
            .aria_orientation(match self.axis {
                Axis::Horizontal => accesskit::Orientation::Horizontal,
                Axis::Vertical => accesskit::Orientation::Vertical,
            })
            .when_some(self.accessibility_label, |this, label| {
                this.aria_label(label)
            })
            .when(!radios.is_empty(), |this| {
                this.on_key_down(move |event, window, cx| {
                    let Some(target) = roving.target(&event.keystroke, window) else {
                        return;
                    };
                    cx.stop_propagation();
                    roving.focus_handle(target).focus(window, cx);
                    // A radio group moves the selection with focus.
                    if let Some(on_change) = &selectors[target] {
                        on_change(true, &ClickEvent::default(), window, cx);
                    }
                })
            })
            .children(self.children)
            .children(radios)
            .refine_style(&self.style)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    use gpui::{Context, Element as _, Render, TestAppContext, VisualTestContext, px};

    struct Harness {
        checked: Rc<RefCell<usize>>,
        requests: Rc<RefCell<Vec<usize>>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let checked = *self.checked.borrow();
            div()
                .tab_group()
                .child(
                    RadioGroup::new("format")
                        .axis(Axis::Horizontal)
                        .radios((0..4).map(|ix| {
                            let requests = self.requests.clone();
                            let checked_state = self.checked.clone();
                            Radio::new(("format-option", ix))
                                .checked(checked == ix)
                                .disabled(ix == 2)
                                .size(px(20.))
                                .on_change(move |_, _, _, _| {
                                    requests.borrow_mut().push(ix);
                                    *checked_state.borrow_mut() = ix;
                                })
                        })),
                )
        }
    }

    #[gpui::test]
    fn arrows_home_and_end_move_focus_and_selection_over_enabled_radios(cx: &mut TestAppContext) {
        let checked = Rc::new(RefCell::new(1));
        let requests = Rc::new(RefCell::new(Vec::new()));
        let (view, cx) = cx.add_window_view({
            let checked = checked.clone();
            let requests = requests.clone();
            move |_, _| Harness { checked, requests }
        });
        let redraw = |cx: &mut VisualTestContext| {
            view.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        redraw(cx);
        // Tab lands on the checked radio, the group's only Tab stop, so the
        // first Right moves from option 1 past the disabled option 2.
        cx.update(|window, cx| window.focus_next(cx));
        redraw(cx);

        for (key, expected) in [
            ("right", 3),
            ("right", 0),
            ("left", 3),
            ("home", 0),
            ("end", 3),
        ] {
            cx.simulate_keystrokes(key);
            redraw(cx);
            assert_eq!(*checked.borrow(), expected, "after {key}");
        }
        assert_eq!(*requests.borrow(), vec![3, 0, 3, 0, 3]);

        // Tab leaves the group instead of visiting the other radios.
        cx.update(|window, cx| {
            window.focus_next(cx);
            assert!(window.focused(cx).is_some());
        });
    }

    struct Probe(Rc<RefCell<Option<(Option<Role>, Option<String>)>>>);

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let element = RadioGroup::new("format")
                .accessibility_label("Format")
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
            Some((Some(Role::RadioGroup), Some("Format".to_owned())))
        );
    }
}
