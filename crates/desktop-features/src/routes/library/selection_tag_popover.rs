//! The selection bar's Tag popover (docs/library-control-plan.md, Phase 3, L3): one checkbox
//! per tag in the Library, a dash and "2 of 3" for a tag only some of the selected Resources
//! carry, and a New tag field that keeps to lowercase words and hyphens as it is typed. Each
//! click applies at once.

use super::{CollectionEmitter, ResourceCollectionEvent, ResourceCollectionView};
use crate::features::resource_components::tag_icon;
use crate::routes::library::tag_presenters::{
    ADD_TAG, NEW_TAG, TAG, tag_check, tag_check_label, tag_popover_title,
};
use crate::routes::resources::selection::ManySelection;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use domain::identifiers::{tag_name, typed_tag};
use gpui::{
    AnyElement, App, Context, Entity, Role, SharedString, Subscription, Window, div, prelude::*, px,
};
use gpui_base::{Checkbox, CheckboxState};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, StyledExt as _, h_flex,
    input::{Input, InputEvent, InputState},
    popover::Popover,
    v_flex,
};
use std::collections::BTreeMap;
use std::rc::Rc;

/// The popover's width.
pub(crate) const POPOVER_WIDTH: f32 = 280.;

/// Builds the "New tag" input field shared by the selection bar popover, the detail pane
/// popover, and the row context menu's Tag dialog: normalizes typed text with [`typed_tag`] and
/// invokes `on_enter` on Return.
pub(crate) fn new_tag_input<V: 'static>(
    window: &mut Window,
    cx: &mut Context<V>,
    on_enter: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(NEW_TAG));
    let subscription = cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
        match event {
            // "Code Review" becomes "code-review" as it is typed.
            InputEvent::Change => {
                let value = input.read(cx).value();
                let typed = typed_tag(&value);
                if typed != value.as_ref() {
                    input.update(cx, |input, cx| input.set_value(typed, window, cx));
                }
            }
            InputEvent::PressEnter { .. } => on_enter(this, window, cx),
            _ => {}
        }
    });
    input.update(cx, |input, cx| input.focus(window, cx));
    (input, subscription)
}

/// Callback invoked when a tag checkbox is toggled (`add` is true to apply, false to remove).
pub(crate) type TagToggleHandler = Rc<dyn Fn(String, bool, &mut Window, &mut App)>;

/// Callback invoked when the user submits the "New tag" input via Add or Return.
pub(crate) type TagAddHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Shared tag picker body: heading, scrollable tag checkboxes, and the New tag field with Add.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_tag_picker_body(
    id_prefix: &'static str,
    title: String,
    tags: &[String],
    counts: &BTreeMap<String, usize>,
    selected: usize,
    input: &Entity<InputState>,
    on_toggle: &TagToggleHandler,
    on_add_typed: TagAddHandler,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id(SharedString::from(format!("{id_prefix}-tag-popover-body")))
        .w(px(POPOVER_WIDTH))
        .gap_3()
        .when(!title.is_empty(), |this| {
            this.child(div().text_sm().font_semibold().child(title))
        })
        .when(!tags.is_empty(), |this| {
            this.child(render_tag_checkboxes(
                id_prefix, tags, counts, selected, on_toggle, cx,
            ))
        })
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Input::new(input).aria_label(NEW_TAG).flex_1())
                .child(
                    app_button(
                        SharedString::from(format!("{id_prefix}-add-tag")),
                        ButtonRole::Neutral,
                    )
                    .label(ADD_TAG)
                    .on_click(move |_, window, cx| {
                        on_add_typed(window, cx);
                    }),
                ),
        )
        .into_any_element()
}

/// The open Tag popover: its New tag field.
pub(super) struct TagPopover {
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl ResourceCollectionView {
    /// Opens the Tag popover with an empty New tag field, focused.
    fn open_tag_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (input, subscription) = new_tag_input(window, cx, |this, window, cx| {
            this.add_typed_tag(window, cx);
        });
        self.tag_popover = Some(TagPopover {
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn close_tag_popover(&mut self, cx: &mut Context<Self>) {
        if self.tag_popover.take().is_some() {
            cx.notify();
        }
    }

    /// Add: gives the typed tag to every selected Resource. A tag the Library has already is
    /// ticked, not made twice: tags are their names.
    fn add_typed_tag(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popover) = &self.tag_popover else {
            return;
        };
        let Some(tag) = tag_name(&popover.input.read(cx).value()) else {
            return;
        };
        popover
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(ResourceCollectionEvent::TagSelected { tag, add: true });
    }

    /// The selection bar's Tag: the button, and the popover it opens.
    pub(super) fn render_tag_button(&self, disabled: bool, cx: &Context<Self>) -> AnyElement {
        let button = app_button("resource-selection-tag", ButtonRole::Neutral)
            .icon(tag_icon())
            .label(TAG)
            .disabled(disabled);
        if disabled {
            return button.into_any_element();
        }
        let selection = self.selection.read(cx);
        let selected = selection.many().map_or(0, ManySelection::len);
        let counts = selection.many_tag_counts().clone();
        let tags = self
            .library_route
            .read(cx)
            .model()
            .library_status_read_model
            .as_deref()
            .map(|status| {
                status
                    .tags
                    .iter()
                    .map(|tag| tag.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let input = self
            .tag_popover
            .as_ref()
            .map(|popover| popover.input.clone());
        let view = cx.weak_entity();
        let emit = CollectionEmitter::new(cx);
        let add = cx.weak_entity();
        let title = tag_popover_title(selected);
        Popover::new("resource-selection-tag-popover")
            .open(self.tag_popover.is_some())
            .anchor(gpui::Anchor::TopRight)
            .on_open_change(move |open, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    if *open {
                        this.open_tag_popover(window, cx);
                    } else {
                        this.close_tag_popover(cx);
                    }
                });
            })
            .accessibility_label(title.clone())
            .accessible_trigger(button)
            .content(move |_, _, cx| {
                let Some(input) = &input else {
                    return div().into_any_element();
                };
                let emit_toggle = emit.clone();
                let on_toggle: TagToggleHandler = Rc::new(move |tag, add, _, cx| {
                    emit_toggle.emit(ResourceCollectionEvent::TagSelected { tag, add }, cx);
                });
                let add_view = add.clone();
                let on_add_typed: TagAddHandler = Rc::new(move |window, cx| {
                    let _ = add_view.update(cx, |this, cx| {
                        this.add_typed_tag(window, cx);
                    });
                });
                render_tag_picker_body(
                    "resource-selection",
                    title.clone(),
                    &tags,
                    &counts,
                    selected,
                    input,
                    &on_toggle,
                    on_add_typed,
                    cx,
                )
            })
            .into_any_element()
    }
}

/// One checkbox per tag: ticked when every selected Resource carries it, a dash and "2 of 3"
/// when only some do. Clicking gives it to all of them, or takes it from all once all have it.
fn render_tag_checkboxes(
    id_prefix: &'static str,
    tags: &[String],
    counts: &BTreeMap<String, usize>,
    selected: usize,
    on_toggle: &TagToggleHandler,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id(SharedString::from(format!("{id_prefix}-tags")))
        .role(Role::Group)
        .aria_label(TAG)
        .max_h(px(240.))
        .overflow_y_scroll()
        .gap_1()
        .children(tags.iter().enumerate().map(|(index, tag)| {
            let check = tag_check(counts.get(tag).copied().unwrap_or(0), selected);
            let state = match (check.checked, check.partial.is_some()) {
                (true, _) => CheckboxState::Checked,
                (false, true) => CheckboxState::Indeterminate,
                (false, false) => CheckboxState::Unchecked,
            };
            let on_toggle = Rc::clone(on_toggle);
            let toggled_tag = tag.clone();
            let add = check.adds();
            let mark = match state {
                CheckboxState::Checked => Some(IconName::Check),
                CheckboxState::Indeterminate => Some(IconName::Minus),
                CheckboxState::Unchecked => None,
            };
            let on = mark.is_some();
            Checkbox::new((SharedString::from(format!("{id_prefix}-tag")), index))
                .state(state)
                .accessibility_label(tag_check_label(tag, &check))
                .on_change(move |_, _, window, cx| on_toggle(toggled_tag.clone(), add, window, cx))
                .w_full()
                .rounded(cx.theme().radius)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .py_0p5()
                        .items_center()
                        .text_sm()
                        .child(
                            div()
                                .flex_none()
                                .size_4()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .border_1()
                                .border_color(if on {
                                    cx.theme().primary
                                } else {
                                    cx.theme().input
                                })
                                .when(on, |this| this.bg(cx.theme().primary))
                                .children(mark.map(|mark| {
                                    Icon::new(mark)
                                        .size_3()
                                        .text_color(cx.theme().primary_foreground)
                                })),
                        )
                        .child(div().min_w_0().truncate().child(tag.clone()))
                        .children(check.partial.map(|partial| {
                            div()
                                .ml_auto()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(partial)
                        })),
                )
        }))
        .into_any_element()
}
