//! The centred empty state Usage and Evals show in place of their body
//! ([`crate::presenters::harness_page_empty`]), with its one button.

use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::empty_state::EmptyState;
use gpui::{AnyElement, App, IntoElement as _, Window};

use crate::presenters::{EmptyStateAction, HarnessPageEmpty};

/// `id`'s empty state. Finish setup opens Setup and New skill creates one; Choose harnesses runs
/// `choose_harnesses`, which opens Settings › Harnesses from the page's own event.
pub(crate) fn harness_page_empty(
    id: &'static str,
    empty: HarnessPageEmpty,
    choose_harnesses: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let button = app_button(
        gpui::SharedString::from(format!("{id}-action")),
        ButtonRole::Primary,
    )
    .label(empty.action.label());
    let button = match empty.action {
        EmptyStateAction::FinishSetup => button.on_click(|_, window, cx| {
            window.dispatch_action(Box::new(crate::actions::ShowSetup), cx);
        }),
        EmptyStateAction::ChooseHarnesses => {
            button.on_click(move |_, window, cx| choose_harnesses(window, cx))
        }
        EmptyStateAction::NewSkill => button.on_click(|_, window, cx| {
            window.dispatch_action(Box::new(crate::actions::NewResource), cx);
        }),
    };
    EmptyState::new(id, empty.title, empty.description)
        .action(button)
        .into_any_element()
}
