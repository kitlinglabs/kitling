//! Collection pieces shared by the Prompts and Contexts routes.
//!
//! They are the borderless search field and the list header that holds it, the list column with
//! its keyboard moves, refresh failure and status lines, a list row, the paged "Load more"
//! action, the one-pane layout of a narrow window with its
//! back control, and the message a finished save leaves. Routes own the collection state and pass
//! it in.

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, FocusHandle, Pixels, Role,
    ScrollStrategy, SharedString, Stateful, UniformListScrollHandle, Window, div, prelude::*, px,
};
use gpui_base::{ObservedElement, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName,
    button::Button,
    input::{Input, InputEvent, InputState},
};

use crate::actions::{
    OpenSelectedResource, SelectFirstResource, SelectLastResource, SelectNextResource,
    SelectPreviousResource,
};
use crate::features::retry::refresh_failed;
use crate::routes::paged_query_collection::{PagedQueryCollection, QueriedPage, REFRESH_FAILED};
use desktop_app::content_authoring::AuthoringCompletion;
use desktop_ui::primitives::button::{ButtonRole, CONTROL_HEIGHT, button, icon_button};
use desktop_ui::primitives::list_row::list_row_selection;
use desktop_ui::primitives::status::{Tone, plain_status_line};
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{LIBRARY_COMPACT_WIDTH, WINDOW_TOOLBAR_HEIGHT};

pub fn search_field(
    id: impl Into<ElementId>,
    search: &Entity<InputState>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let id = id.into();
    let clear_id = ElementId::NamedChild(std::sync::Arc::new(id.clone()), "clear".into());
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(CONTROL_HEIGHT))
        .rounded_md()
        .bg(cx.theme().muted.opacity(0.45))
        .child(
            Input::new(search)
                .aria_label(label)
                .appearance(false)
                .when(!search.read(cx).value().is_empty(), |field| {
                    let input = search.downgrade();
                    let clear = icon_button(clear_id, "Clear search", IconName::Close, cx)
                        .on_click(move |_, window, cx| {
                            let _ = input.update(cx, |state, cx| {
                                state.set_value("", window, cx);
                                cx.emit(InputEvent::Change);
                            });
                        });
                    field.suffix(clear)
                })
                .prefix(Icon::new(IconName::Search).size_4())
                .flex_1()
                .h_full(),
        )
}

pub const COLLECTION_HEADER_HEIGHT: f32 = WINDOW_TOOLBAR_HEIGHT;

pub fn search_header(
    id: impl Into<ElementId>,
    search: &Entity<InputState>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .h(px(COLLECTION_HEADER_HEIGHT))
        .px_3()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(search_field(id, search, label, cx).w_full())
}

/// The top row of a route state with no toolbar (an empty state, a loading page, a detail),
/// where the route's toolbar takes the titlebar's place.
///
/// A blank band over the top of a `relative` parent, the toolbar row's height, that drags the
/// window as the titlebar would. It takes no layout space, so the state looks the same whether or not the window's own titlebar
/// row is above it. Add it before the content, so the content's controls handle a press first.
pub fn toolbar_drag_band(id: impl Into<ElementId>, drag: &WindowDrag) -> Stateful<Div> {
    drag.apply(
        div()
            .id(id)
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(WINDOW_TOOLBAR_HEIGHT)),
    )
}

/// One list row.
///
/// It shows its title, the brand-orange edge while selected (as in the Library list), and
/// a dot while it has unsaved changes. It is a selectable option of its list (a list box), as
/// the Library's rows are. The dot is a non-text mark, so when `unsaved` is true `collection_row`
/// appends `", unsaved changes"` to `label`. The list keeps keyboard focus, so rows are not Tab
/// stops; callers add the click handler, the keyboard marks, and anything after the title.
pub fn collection_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    title: SharedString,
    selected: bool,
    unsaved: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let theme = cx.theme();
    let label = label.into();
    let label = if unsaved {
        SharedString::from(format!("{label}, unsaved changes"))
    } else {
        label
    };
    list_row_selection(id, label, selected, cx)
        .size_full()
        .flex()
        .items_center()
        .gap_2()
        .px_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_color(theme.foreground)
                .truncate()
                .child(title),
        )
        .when(unsaved, |this| {
            this.child(
                div()
                    .flex_none()
                    .size(px(6.))
                    .rounded_full()
                    .bg(theme.list_active_border),
            )
        })
}

pub const SPLIT_PANES_MIN_WIDTH: f32 = 600.;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PaneLayout {
    #[default]
    Split,
    Stacked,
}

impl PaneLayout {
    /// The layout for a window `window_width` wide whose content column is `content_width`
    /// wide. A compact window shows one pane at a time, as the Library does, and so does any
    /// content column too narrow for both (a narrow window with its sidebar shown).
    #[must_use]
    pub fn for_widths(window_width: Pixels, content_width: Pixels) -> Self {
        if window_width < px(LIBRARY_COMPACT_WIDTH) || content_width < px(SPLIT_PANES_MIN_WIDTH) {
            Self::Stacked
        } else {
            Self::Split
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StackedPane {
    #[default]
    List,
    Detail,
}

pub fn back_to_list_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Button {
    icon_button(id, label, IconName::ArrowLeft, cx)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListMove {
    Previous,
    Next,
    First,
    Last,
}

impl ListMove {
    #[must_use]
    pub fn target(self, current: usize, count: usize) -> Option<usize> {
        let last = count.checked_sub(1)?;
        if current > last {
            return None;
        }
        Some(match self {
            Self::Previous => current.saturating_sub(1),
            Self::Next => (current + 1).min(last),
            Self::First => 0,
            Self::Last => last,
        })
    }
}

pub fn move_list_focus<V: 'static>(
    focus: &mut Option<usize>,
    scroll: &UniformListScrollHandle,
    movement: ListMove,
    count: usize,
    cx: &mut Context<V>,
) {
    let Some(current) = *focus else {
        cx.propagate();
        return;
    };
    if let Some(target) = movement.target(current, count)
        && target != current
    {
        scroll.scroll_to_item(target, ScrollStrategy::Nearest);
        *focus = Some(target);
        cx.notify();
    }
}

pub fn list_column(header: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .border_r_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().colors.list)
        .child(header)
}

pub fn list_box<V: 'static>(
    id: &'static str,
    label: impl Into<SharedString>,
    focus: &FocusHandle,
    key_context: &'static str,
    open: fn(&mut V, &mut Window, &mut Context<V>),
    move_by: fn(&mut V, ListMove, &mut Context<V>),
    cx: &Context<V>,
) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .role(Role::ListBox)
        .aria_label(label)
        .flex_1()
        .min_h_0()
        .track_focus(&focus.clone().tab_stop(true))
        .key_context(key_context)
        .on_action(
            cx.listener(move |this, _: &OpenSelectedResource, window, cx| {
                open(this, window, cx);
            }),
        )
        .on_action(cx.listener(move |this, _: &SelectPreviousResource, _, cx| {
            move_by(this, ListMove::Previous, cx);
        }))
        .on_action(cx.listener(move |this, _: &SelectNextResource, _, cx| {
            move_by(this, ListMove::Next, cx);
        }))
        .on_action(cx.listener(move |this, _: &SelectFirstResource, _, cx| {
            move_by(this, ListMove::First, cx);
        }))
        .on_action(cx.listener(move |this, _: &SelectLastResource, _, cx| {
            move_by(this, ListMove::Last, cx);
        }))
}

pub fn refresh_failed_row(
    id: &'static str,
    retry_id: &'static str,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .px_4()
        .pb_2()
        .child(refresh_failed(id, REFRESH_FAILED, retry_id, on_retry))
}

/// A list column's one-line status (nothing matches the search, nothing yet), centred.
pub fn list_status(
    id: &'static str,
    text: impl Into<SharedString>,
    cx: &App,
) -> gpui_base::ObservedElement<Stateful<Div>> {
    plain_status_line(id, text, Tone::Neutral, cx)
        .p_4()
        .text_sm()
        .text_center()
}

pub(crate) fn load_more_footer<P: QueriedPage>(
    id: impl Into<ElementId>,
    noun: &str,
    collection: &PagedQueryCollection<P>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Option<AnyElement> {
    collection.has_more().then(|| {
        let loading = collection.is_loading();
        let loaded = collection.entries().len();
        let total = collection.total_count();
        div()
            .flex()
            .justify_center()
            .p_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                button(id, ButtonRole::Neutral)
                    .label(if loading { "Loading more" } else { "Load more" })
                    .tooltip(format!("Showing {loaded} of {total} {noun}"))
                    .disabled(loading)
                    .on_click(on_click),
            )
            .into_any_element()
    })
}

#[derive(Clone, Copy, Debug)]
pub struct AuthoredNoun {
    pub item: &'static str,
    pub access: &'static str,
}

/// What a finished save leaves in the route's error line: nothing once it saved or went stale,
/// otherwise what kept the latest edits from being saved.
#[must_use]
pub fn authoring_completion_message(
    completion: AuthoringCompletion,
    noun: AuthoredNoun,
) -> Option<SharedString> {
    match completion {
        AuthoringCompletion::Saved | AuthoringCompletion::Stale => None,
        AuthoringCompletion::NewerEdits => {
            Some("Earlier changes were saved. Save again to include your latest edits.".into())
        }
        AuthoringCompletion::Conflict => Some(
            format!(
                "This {} changed elsewhere. Your edits are preserved; review and save again.",
                noun.item
            )
            .into(),
        ),
        AuthoringCompletion::UnexpectedOutcome => {
            Some(format!("{} access returned the wrong mutation result.", noun.access).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_ui::rendered_node;
    use gpui::{IntoElement, Render};

    #[test]
    fn list_moves_stay_within_the_loaded_rows() {
        assert_eq!(ListMove::Previous.target(0, 10), Some(0));
        assert_eq!(ListMove::Previous.target(4, 10), Some(3));
        assert_eq!(ListMove::Next.target(4, 10), Some(5));
        assert_eq!(ListMove::Next.target(9, 10), Some(9));
        assert_eq!(ListMove::First.target(8, 10), Some(0));
        assert_eq!(ListMove::Last.target(1, 10), Some(9));
    }

    #[test]
    fn list_moves_ignore_a_stale_or_empty_list() {
        assert_eq!(ListMove::Last.target(10, 10), None);
        assert_eq!(ListMove::Next.target(0, 0), None);
    }

    #[test]
    fn save_messages_name_the_routes_content() {
        let note = AuthoredNoun {
            item: "note",
            access: "Context",
        };
        assert_eq!(
            authoring_completion_message(AuthoringCompletion::Saved, note),
            None
        );
        assert_eq!(
            authoring_completion_message(AuthoringCompletion::Stale, note),
            None
        );
        assert_eq!(
            authoring_completion_message(AuthoringCompletion::NewerEdits, note).as_deref(),
            Some("Earlier changes were saved. Save again to include your latest edits.")
        );
        assert_eq!(
            authoring_completion_message(AuthoringCompletion::Conflict, note).as_deref(),
            Some("This note changed elsewhere. Your edits are preserved; review and save again.")
        );
        assert_eq!(
            authoring_completion_message(AuthoringCompletion::UnexpectedOutcome, note).as_deref(),
            Some("Context access returned the wrong mutation result.")
        );
    }

    struct Harness {
        collection: PagedQueryCollection<engine::prompts::PromptPage>,
        unsaved: bool,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(collection_row(
                    "row",
                    "Daily standup",
                    "Daily standup".into(),
                    true,
                    self.unsaved,
                    cx,
                ))
                .children(load_more_footer(
                    "load-more",
                    "prompts",
                    &self.collection,
                    |_, _, _| {},
                    cx,
                ))
        }
    }

    #[test]
    fn a_content_column_narrower_than_both_panes_stacks_them() {
        // The verify runner's compact window, with and without the sidebar.
        assert_eq!(
            PaneLayout::for_widths(px(720.), px(448.)),
            PaneLayout::Stacked
        );
        assert_eq!(
            PaneLayout::for_widths(px(720.), px(720.)),
            PaneLayout::Stacked
        );
        // Just wide enough for the Library's split, but beside a sidebar the user showed.
        assert_eq!(
            PaneLayout::for_widths(px(800.), px(528.)),
            PaneLayout::Stacked
        );
        assert_eq!(
            PaneLayout::for_widths(px(800.), px(800.)),
            PaneLayout::Split
        );
        assert_eq!(
            PaneLayout::for_widths(px(1280.), px(1008.)),
            PaneLayout::Split
        );
    }

    #[gpui::test]
    fn scaffold_names_rows_and_load_more(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let mut collection = PagedQueryCollection::new(1, None);
        collection.pages_mut().accept(engine::prompts::PromptPage {
            offset: 0,
            limit: 1,
            query: String::new(),
            total_count: 3,
            entries: vec![domain::prompt_context::PromptSummary {
                id: domain::identifiers::PromptId::try_new("prompt-1")
                    .unwrap_or_else(|error| panic!("{error}")),
                name: "Daily standup".into(),
                slug: "daily-standup".into(),
                description: String::new(),
                content_format: domain::prompt_context::ContentFormat::Markdown,
                digest: "digest".into(),
                updated_at: "2026-12-06T00:00:00Z".into(),
            }],
        });
        let (view, cx) = cx.add_window_view(|_, _| Harness {
            collection,
            unsaved: false,
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let row = rendered_node(window, "row");
            assert_eq!(row.role(), Some(Role::ListBoxOption));
            assert_eq!(row.label(), Some("Daily standup"));
            assert_eq!(row.selected(), Some(true));
            let load_more = rendered_node(window, "load-more");
            assert_eq!(load_more.role(), Some(Role::Button));
            assert_eq!(load_more.label(), Some("Load more"));
        });
        view.update(cx, |view, cx| {
            view.unsaved = true;
            view.collection.set_loading(true);
            cx.notify();
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let row = rendered_node(window, "row");
            assert_eq!(row.label(), Some("Daily standup, unsaved changes"));
            let load_more = rendered_node(window, "load-more");
            assert_eq!(load_more.label(), Some("Loading more"));
        });
    }
}
