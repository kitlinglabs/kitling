//! Menu helpers shared across routes: More-actions buttons, view-bound menu items, and
//! checkable option lists.

use desktop_ui::primitives::button::icon_button;
use gpui::{App, Context, ElementId, SharedString, WeakEntity, Window};
use gpui_component::{
    IconName,
    button::Button,
    menu::{PopupMenu, PopupMenuItem},
};

/// An ellipsis toolbar button whose accessible name and default tooltip are `label`.
pub(crate) fn more_actions_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Button {
    icon_button(id, label, IconName::Ellipsis, cx)
}

/// A menu item that calls `on_click` on `view` if the view is still alive.
pub(crate) fn view_item<V: 'static>(
    view: &WeakEntity<V>,
    label: impl Into<SharedString>,
    on_click: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> PopupMenuItem {
    let view = view.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = view.update(cx, |this, cx| on_click(this, window, cx));
    })
}

pub(crate) fn checked_items<T, S>(
    menu: PopupMenu,
    options: impl IntoIterator<Item = T>,
    is_selected: impl Fn(&T) -> bool,
    label: impl Fn(&T) -> S,
    on_select: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> PopupMenu
where
    T: Clone + 'static,
    S: Into<SharedString>,
{
    options.into_iter().fold(menu, |menu, option| {
        let checked = is_selected(&option);
        let text = label(&option);
        let on_select = on_select.clone();
        menu.item(
            PopupMenuItem::new(text)
                .checked(checked)
                .on_click(move |_, window, cx| on_select(option.clone(), window, cx)),
        )
    })
}

/// What a sort control says: "Sort: Name".
pub(crate) fn sort_label(choice: &str) -> String {
    format!("Sort: {choice}")
}

/// A toolbar button that opens a sort menu and says what it sorts by. `icon_only`, for a row
/// without room for the words, needs a tooltip that says it.
pub(crate) fn sort_button(id: &'static str, choice: &str, icon_only: bool, cx: &App) -> Button {
    let button = if icon_only {
        desktop_ui::primitives::button::toolbar_button(id, cx)
    } else {
        filter_button(id, sort_label(choice), cx)
    };
    button.icon(IconName::SortAscending)
}

/// A toolbar button that opens a filter menu.
pub(crate) fn filter_button(
    id: &'static str,
    label: impl Into<gpui::SharedString>,
    cx: &gpui::App,
) -> gpui_component::button::Button {
    use gpui::Styled as _;
    desktop_ui::primitives::button::toolbar_button(id, cx)
        .px_2()
        .label(label)
}
