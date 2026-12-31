//! Collection pieces shared by the Prompts and Contexts routes, which own the collection state
//! and pass it in.

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, FocusHandle, Pixels, Role,
    ScrollStrategy, SharedString, Stateful, UniformListScrollHandle, Window, div, prelude::*, px,
    uniform_list,
};
use gpui_base::{ObservedElement, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName,
    button::Button,
    input::{Input, InputEvent, InputState},
    resizable::{ResizableState, h_resizable, resizable_panel},
    scroll::ScrollableElement as _,
};
use std::ops::Range;

use crate::actions::{
    OpenSelectedResource, SelectFirstResource, SelectLastResource, SelectNextResource,
    SelectPreviousResource,
};
use crate::features::retry::refresh_failed;
use crate::routes::paged_query_collection::{PagedQueryCollection, QueriedPage, REFRESH_FAILED};
use desktop_app::content_authoring::AuthoringCompletion;
use desktop_ui::primitives::button::{ButtonRole, CONTROL_HEIGHT, button, icon_button};
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::hidden_heading::hidden_page_heading;
use desktop_ui::primitives::list_row::list_row_selection;
use desktop_ui::primitives::status::{Tone, plain_status_line};
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{LIBRARY_COMPACT_WIDTH, PAGE_GUTTER, WINDOW_TOOLBAR_HEIGHT};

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

/// A page toolbar's create button, last on its row. `label` names what it creates ("New skill");
/// `icon_only`, for a row without room for the words, moves them to the tooltip.
pub(crate) fn new_button(
    id: &'static str,
    label: impl Into<SharedString>,
    icon_only: bool,
) -> Button {
    let label = label.into();
    button(id, ButtonRole::Neutral)
        .icon(IconName::Plus)
        .accessibility_label(label.clone())
        .map(|button| {
            if icon_only {
                button.tooltip(label)
            } else {
                button.label(label)
            }
        })
}

/// A list column's toolbar: the page's name and how many it lists, its search, and New. Beside
/// the details the column is too narrow for one row, so the search goes under the name.
fn list_header(
    ids: &ListColumnIds,
    layout: PaneLayout,
    total: usize,
    search: &Entity<InputState>,
    new_item: Button,
    cx: &App,
) -> Div {
    let noun = if total == 1 {
        ids.singular_noun
    } else {
        ids.plural_noun
    };
    let name = div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .child(
            // The page's hidden heading names it for assistive technology.
            div()
                .id("collection-page-name")
                .test_support()
                .text_base()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(ids.title),
        )
        .child(
            div()
                .id("collection-count")
                .test_support()
                .role(Role::Status)
                .aria_label(format!("{total} {noun}"))
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(total.to_string()),
        );
    let field = search_field(ids.search, search, ids.search_label, cx);
    let row = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .h(px(COLLECTION_HEADER_HEIGHT))
        .child(name);
    let header = div()
        .flex()
        .flex_col()
        .flex_none()
        .px(px(PAGE_GUTTER))
        .border_b_1()
        .border_color(cx.theme().border);
    match layout {
        PaneLayout::Split => header
            .child(row.child(new_item))
            .child(field.w_full().mb_2()),
        PaneLayout::Stacked => header.child(
            row.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .child(field.flex_1().max_w(px(280.))),
            )
            .child(new_item),
        ),
    }
}

/// A band that drags the window as the titlebar would, in a route state with no toolbar.
///
/// It overlays the top of a `relative` parent and takes no layout space. Add it before the
/// content, so the content's controls handle a press first.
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

/// A selectable option of its list box.
///
/// The unsaved dot is a non-text mark, so `unsaved` appends `", unsaved changes"` to `label`.
/// The list keeps keyboard focus, so rows are not Tab stops; callers add the click handler, the
/// keyboard marks, and anything after the title.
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
        .px(px(PAGE_GUTTER))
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

/// The narrowest list column that fits its name, count and New on one row.
pub(crate) const LIST_COLUMN_MIN_WIDTH: f32 = 264.;
/// [`LIST_COLUMN_MIN_WIDTH`] beside the narrowest details.
pub const SPLIT_PANES_MIN_WIDTH: f32 = 644.;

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
        .px(px(PAGE_GUTTER))
        .pb_2()
        .child(refresh_failed(id, REFRESH_FAILED, retry_id, on_retry))
}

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
pub(crate) struct PaneWidths {
    pub(crate) list: f32,
    pub(crate) list_min: f32,
    pub(crate) list_max: f32,
    pub(crate) detail_min: f32,
}

pub(crate) fn route_root(
    id: &'static str,
    heading_id: &'static str,
    label: &'static str,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Main)
        .aria_label(label)
        .child(hidden_page_heading(heading_id, label))
        .relative()
        .flex()
        .size_full()
        .min_w_0()
        .min_h_0()
}

pub(crate) fn first_read_loading(
    route: Stateful<Div>,
    drag_id: &'static str,
    drag: &WindowDrag,
    loading_id: &'static str,
    loading_label: &'static str,
    cx: &App,
) -> AnyElement {
    route
        .child(toolbar_drag_band(drag_id, drag))
        .child(
            div()
                .flex_1()
                .px(px(PAGE_GUTTER))
                .pt(px(WINDOW_TOOLBAR_HEIGHT))
                .child(loading_panel(loading_id, loading_label, cx)),
        )
        .into_any_element()
}

pub(crate) fn centered_state(
    route: Stateful<Div>,
    drag_id: &'static str,
    drag: &WindowDrag,
    banner: Option<AnyElement>,
    content: impl IntoElement,
) -> AnyElement {
    route
        .when(banner.is_some(), |this| this.flex_col().gap_3())
        .items_center()
        .justify_center()
        .child(toolbar_drag_band(drag_id, drag))
        .children(banner)
        .child(content)
        .into_any_element()
}

pub(crate) fn pane_toolbar(
    drag: &WindowDrag,
    back: Option<impl IntoElement>,
    actions: impl IntoElement,
) -> Div {
    drag.apply(
        div()
            .flex()
            .items_center()
            .flex_none()
            .h(px(COLLECTION_HEADER_HEIGHT))
            .px(px(PAGE_GUTTER))
            .gap_2()
            .children(back)
            .child(div().flex_1())
            .child(actions),
    )
}

pub(crate) fn with_back_header(
    drag: &WindowDrag,
    back: Option<impl IntoElement>,
    body: impl IntoElement,
) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .children(back.map(|back| {
            drag.apply(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(COLLECTION_HEADER_HEIGHT))
                    .px(px(PAGE_GUTTER))
                    .child(back),
            )
        }))
        .child(body)
        .into_any_element()
}

pub(crate) fn centered_pane(
    drag: &WindowDrag,
    back: Option<impl IntoElement>,
    content: impl IntoElement,
) -> AnyElement {
    let body = div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p_6()
        .child(content);
    with_back_header(drag, back, body)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn split_or_stacked(
    route: Stateful<Div>,
    layout: PaneLayout,
    show_detail_when_stacked: bool,
    panes_id: &'static str,
    panel_sizes: &Entity<ResizableState>,
    widths: PaneWidths,
    list: impl FnOnce() -> AnyElement,
    detail: impl FnOnce() -> AnyElement,
) -> AnyElement {
    if layout == PaneLayout::Stacked {
        return route
            .child(if show_detail_when_stacked {
                detail()
            } else {
                list()
            })
            .into_any_element();
    }
    route
        .child(
            h_resizable(panes_id)
                .with_state(panel_sizes)
                .child(
                    resizable_panel()
                        .flex_none()
                        .size(px(widths.list))
                        .size_range(px(widths.list_min)..px(widths.list_max))
                        .child(list()),
                )
                .child(
                    resizable_panel()
                        .size_range(px(widths.detail_min)..Pixels::MAX)
                        .child(detail()),
                ),
        )
        .into_any_element()
}

pub(crate) fn list_focus_ring(focus: &FocusHandle, window: &Window) -> bool {
    window.last_input_was_keyboard() && focus.is_focused(window)
}

pub(crate) struct ListColumnIds {
    /// The page's name, before its search.
    pub(crate) title: &'static str,
    pub(crate) search: &'static str,
    pub(crate) search_label: &'static str,
    pub(crate) refresh_failed: &'static str,
    pub(crate) refresh_retry: &'static str,
    pub(crate) list: &'static str,
    pub(crate) rows: &'static str,
    pub(crate) load_more: &'static str,
    pub(crate) singular_noun: &'static str,
    pub(crate) plural_noun: &'static str,
    pub(crate) key_context: &'static str,
}

pub(crate) type RenderRowFn<V> = fn(&V, usize, bool, bool, &Context<V>) -> Option<Stateful<Div>>;

pub(crate) struct ListColumn<'a, V: 'static, P: QueriedPage> {
    pub(crate) ids: ListColumnIds,
    pub(crate) layout: PaneLayout,
    /// How many the page lists, loaded or not.
    pub(crate) total: usize,
    pub(crate) new_item: Button,
    pub(crate) window_drag: &'a WindowDrag,
    pub(crate) query: &'a Entity<InputState>,
    pub(crate) collection: &'a PagedQueryCollection<P>,
    pub(crate) count: usize,
    pub(crate) list_label: String,
    pub(crate) focus_handle: &'a FocusHandle,
    pub(crate) focus_index: Option<usize>,
    pub(crate) scroll: &'a UniformListScrollHandle,
    pub(crate) empty_status: Option<(&'static str, &'static str)>,
    pub(crate) leading_row: Option<AnyElement>,
    pub(crate) render_row: RenderRowFn<V>,
    pub(crate) open_focused: fn(&mut V, &mut Window, &mut Context<V>),
    pub(crate) move_focus: fn(&mut V, ListMove, &mut Context<V>),
    pub(crate) retry: fn(&mut V, &mut Context<V>),
    pub(crate) load_more: fn(&mut V, &mut Context<V>),
}

pub(crate) fn render_list_column<V: 'static, P: QueriedPage>(
    spec: ListColumn<'_, V, P>,
    window: &Window,
    cx: &Context<V>,
) -> AnyElement {
    let list_has_focus = spec.focus_handle.is_focused(window);
    let focus_ring = list_focus_ring(spec.focus_handle, window);
    let focus_index = spec.focus_index;
    let render_row = spec.render_row;
    let list_scroll = spec.scroll.clone();
    let header = list_header(
        &spec.ids,
        spec.layout,
        spec.total,
        spec.query,
        spec.new_item,
        cx,
    );
    let rows = uniform_list(
        spec.ids.rows,
        spec.count,
        cx.processor(move |this, range: Range<usize>, _, cx| {
            range
                .filter_map(|index| {
                    render_row(
                        this,
                        index,
                        list_has_focus && focus_index == Some(index),
                        focus_ring && focus_index == Some(index),
                        cx,
                    )
                })
                .collect::<Vec<_>>()
        }),
    )
    .track_scroll(&list_scroll)
    .flex_1()
    .min_h_0()
    .w_full();
    let retry = spec.retry;
    let load_more = spec.load_more;
    list_column(spec.window_drag.apply(header), cx)
        .when(spec.collection.error().is_some(), |this| {
            this.child(refresh_failed_row(
                spec.ids.refresh_failed,
                spec.ids.refresh_retry,
                cx.listener(move |this, _, _, cx| retry(this, cx)),
            ))
        })
        .when_some(spec.empty_status, |this, (id, text)| {
            this.child(list_status(id, text, cx))
        })
        .child(
            list_box(
                spec.ids.list,
                spec.list_label,
                spec.focus_handle,
                spec.ids.key_context,
                spec.open_focused,
                spec.move_focus,
                cx,
            )
            .flex()
            .flex_col()
            .children(spec.leading_row)
            .child(rows)
            .vertical_scrollbar(&list_scroll),
        )
        .children(load_more_footer(
            spec.ids.load_more,
            spec.ids.plural_noun,
            spec.collection,
            cx.listener(move |this, _, _, cx| load_more(this, cx)),
            cx,
        ))
        .into_any_element()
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

    proptest::proptest! {
        #[test]
        fn list_moves_stay_within_the_loaded_rows(current in 0..12_usize, count in 0..12_usize) {
            let within = |target: usize| (current < count).then_some(target);
            for (movement, expected) in [
                (ListMove::Previous, within(if current == 0 { 0 } else { current - 1 })),
                (
                    ListMove::Next,
                    within(if current + 1 == count { current } else { current + 1 }),
                ),
                (ListMove::First, within(0)),
                (ListMove::Last, count.checked_sub(1).and_then(within)),
            ] {
                proptest::prop_assert_eq!(movement.target(current, count), expected);
            }
        }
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
        assert_eq!(
            PaneLayout::for_widths(px(720.), px(448.)),
            PaneLayout::Stacked,
            "the verify runner's compact window with the sidebar"
        );
        assert_eq!(
            PaneLayout::for_widths(px(720.), px(720.)),
            PaneLayout::Stacked,
            "the verify runner's compact window without the sidebar"
        );
        assert_eq!(
            PaneLayout::for_widths(px(800.), px(528.)),
            PaneLayout::Stacked,
            "wide enough for the Library's split, but beside a sidebar the user showed"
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
