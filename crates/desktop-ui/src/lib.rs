//! Kitling's leaf UI layer: the design tokens, the bundled themes, and the source-owned
//! primitives every route composes (see README.md). It knows no product vocabulary and depends
//! on nothing but GPUI.

pub mod primitives;
pub mod theme;
pub mod tokens;

/// The role, name, selection, and focus the last frame rendered for the element `id`,
/// read from `gpui-base`'s test observation (every gpui-component control registers).
///
/// # Panics
///
/// Panics when no element `id` was rendered.
#[cfg(any(test, feature = "test-support"))]
pub fn rendered_node(
    window: &gpui::Window,
    id: impl Into<gpui::ElementId>,
) -> gpui_base::test_support::ElementSnapshot {
    let id = id.into();
    gpui_base::test_support::find(window, &[], &id)
        .unwrap_or_else(|| panic!("no rendered element {id:?}"))
}

/// Presses and releases `key`, the sequence GPUI turns into a keyboard click on the
/// focused control.
///
/// # Panics
///
/// Panics when `key` is not a keystroke.
#[cfg(any(test, feature = "test-support"))]
pub fn press(cx: &mut gpui::VisualTestContext, key: &str) {
    let keystroke = gpui::Keystroke::parse_with_os(key, gpui::OperatingSystem::Mac)
        .unwrap_or_else(|error| panic!("invalid test keystroke {key}: {error}"));
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
}

/// Kitling's notices, settings rows, and form fields are gpui-component widgets; each announces
/// the accessibility role and name its surface needs.
#[cfg(test)]
mod library_widget_tests {
    use gpui::{Context, IntoElement, ParentElement as _, Render, Role, SharedString, Window, div};
    use gpui_component::{
        alert::Alert,
        form,
        group_box::GroupBoxVariants as _,
        setting::{SettingPanel, SettingRow},
    };

    use super::rendered_node;

    struct Harness;

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(Alert::error("save-error", "Try again.").title("Couldn't save"))
                .child(
                    SettingPanel::new(SharedString::from("settings-section-Theme"))
                        .fill()
                        .title("Theme")
                        .description("Follow macOS or keep a fixed appearance.")
                        .child(
                            SettingRow::new("theme-preference-row", "Application theme")
                                .description("Light")
                                .accessibility_description("Light")
                                .field(div()),
                        ),
                )
                .child(
                    form::field()
                        .id("form-field-Name")
                        .label("Name")
                        .description("Shown in the Library.")
                        .error("Name is required.")
                        .child(div().child("input")),
                )
        }
    }

    #[gpui::test]
    fn notices_settings_and_fields_announce_their_role_and_name(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Harness);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let notice = rendered_node(window, "save-error");
            assert_eq!(notice.role(), Some(Role::Alert));
            assert_eq!(notice.label(), Some("Couldn't save. Try again."));

            let section = rendered_node(window, "settings-section-Theme");
            assert_eq!(section.role(), Some(Role::Group));
            assert_eq!(section.label(), Some("Theme"));

            let row = rendered_node(window, "theme-preference-row");
            assert_eq!(row.role(), Some(Role::Group));
            assert_eq!(row.label(), Some("Application theme"));

            // A field is a named group described by its helper text and error, and the
            // error is announced as an alert.
            let field = rendered_node(window, "form-field-Name");
            assert_eq!(field.role(), Some(Role::Group));
            assert_eq!(field.label(), Some("Name"));
            assert_eq!(
                field.description(),
                Some("Shown in the Library. Name is required.")
            );
            let error = rendered_node(window, "error");
            assert_eq!(error.role(), Some(Role::Alert));
            assert_eq!(error.label(), Some("Name is required."));
        });
    }
}

/// `on_click` is the single activation path: GPUI turns Enter or Space released on the
/// focused element that saw it pressed into a keyboard click (`Interactivity::paint_mouse_listeners`
/// in gpui-pre's `elements/div.rs`), with no Kitling key binding involved.
#[cfg(test)]
mod keyboard_activation_tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{ClickEvent, Context, IntoElement, Render, Window, div, prelude::*};

    use super::press;

    struct Harness {
        clicks: Rc<RefCell<Vec<bool>>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            div()
                .id("plain-control")
                .focusable()
                .tab_stop(true)
                .on_click(move |event: &ClickEvent, _, _| {
                    clicks.borrow_mut().push(event.is_keyboard());
                })
        }
    }

    #[gpui::test]
    fn a_focused_plain_control_is_clicked_by_enter_and_space(cx: &mut gpui::TestAppContext) {
        let clicks = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let clicks = clicks.clone();
            move |_, _| Harness { clicks }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(Window::focus_next);
        cx.update(|window, cx| window.draw(cx).clear(cx));

        press(cx, "enter");
        press(cx, "space");
        // A modified press is not an activation.
        press(cx, "shift-enter");

        assert_eq!(*clicks.borrow(), [true, true]);
    }
}
