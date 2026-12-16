//! The detail pane's header: the Resource's kind and name (a field while Edit is on), the
//! refresh and edit status, the actions menu, and the back or close control.

use super::body::reader_column;
use super::{ResourceDetailEvent, ResourceDetailView, emit_on_click};
use crate::actions::SaveResource;
use crate::features::menu::{more_actions_button, view_item};
use crate::features::resource_components::kind_tile as resource_kind_tile;
use crate::features::retry::refresh_failed;
use crate::routes::discover::sources::source_presenters::SHOW_SOURCE;
use crate::routes::paged_query_collection::REFRESH_FAILED;
use crate::routes::resources::resource_presenters::{SHOW_IN_FINDER, TURN_OFF};
use desktop_app::resource_edit_session::{ResourceEditSession, ResourceEditStatus};
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::hidden_heading::hidden_heading;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{PAGE_GUTTER, RESOURCE_PANEL_HEADER_HEIGHT};
use domain::resource::ResourceKind;
use gpui::{
    AnyElement, App, Div, Entity, SharedString, Stateful, WeakEntity, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, StyledExt as _, h_flex,
    input::{Input, InputState},
    kbd::Kbd,
    menu::{DropdownMenu as _, PopupMenuItem},
};

/// The status beside a detail that is being read again.
const UPDATING: &str = "Updating";

use crate::routes::resources::publish::share_sheet::SHARE;
/// More actions → the Skill's eval sheet on the Evals page, as its toolbar there names it.
pub(super) const ADD_EVAL: &str = "Add eval";
pub(super) const EDIT_EVAL: &str = "Edit eval";

/// What the actions menu offers for the shown Resource: its own actions, then those of the
/// source it follows. Version history sits on the Versions row; a marketplace's Update it there
/// on its own row.
#[derive(Clone)]
#[allow(clippy::struct_excessive_bools)] // Menu visibility flags projected once per render.
pub(super) struct DetailActions {
    /// The Resource's kind, which Delete names ("Delete skill…").
    pub(super) kind: ResourceKind,
    /// Whether automatic invocation is allowed; `None` leaves the item out, because an
    /// Instruction has no invocation policy.
    pub(super) model_invocation: Option<bool>,
    /// A mutation of this Resource is in flight, so it cannot be deleted yet.
    pub(super) mutation_pending: bool,
    /// The Resource's file or bundle directory on disk, which Show in Finder and Open in act on.
    pub(super) local_path: Option<std::path::PathBuf>,
    /// A Skill, which Share exports or adds to a marketplace.
    pub(super) shareable: bool,
    /// A Skill, offered Edit eval when it has one (`true`) and Add eval when not; `None`
    /// leaves the item out.
    pub(super) eval: Option<bool>,
    /// Whether Turn off is offered: the Resource is on and not an Instruction (which is never
    /// off). An Off Resource's Off line offers Turn on, so the menu does not repeat it.
    pub(super) turn_off: bool,
    /// The source the Resource follows, whose actions follow the Resource's own; `None` when it
    /// follows none.
    pub(super) source: Option<SourceActions>,
}

/// More actions → "Delete skill…": it names what it deletes, and its sheet follows.
pub(super) fn delete_resource_label(kind: ResourceKind) -> String {
    format!(
        "Delete {}…",
        crate::routes::discover::install::install_questions_presenters::kind_words(kind).0
    )
}

/// The followed source's part of More actions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SourceActions {
    pub(super) followed: FollowedSource,
    /// The list name of the source Settings › Sources lists for this Resource ("rust-skills"),
    /// for Show all from it; `None` for a Kitling pick.
    pub(super) listed_source: Option<String>,
}

/// More actions → "Stop updates to this skill": the scope is this Resource, not its source.
pub(super) fn stop_updates_label(kind: ResourceKind) -> String {
    format!(
        "Stop updates to this {}",
        crate::routes::discover::install::install_questions_presenters::kind_words(kind).0
    )
}

/// More actions → "Show all from rust-skills": the Library filtered to the source's members.
pub(super) fn show_all_from_label(name: &str) -> String {
    format!("Show all from {}", domain::trust::visible_text(name))
}

/// What kind of source a Resource follows: only a git source offers Show source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FollowedSource {
    Git,
    Pick,
}

/// Whether the details are read or edited, which decides the header's edit actions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EditState {
    Reading,
    Editing {
        save: SaveState,
    },
    /// An earlier version is previewed, read-only: there is nothing to edit.
    Previewing,
}

/// Whether Save can make a version of the edit and, when it cannot, whether the edit lacks
/// something the person must enter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SaveState {
    /// The edit has a change Save can make a version of.
    Ready,
    /// The edit changed but has no name or no instructions left.
    NeedsNameAndInstructions,
    /// Nothing to save yet, or a save is running or must be resolved first.
    Unavailable,
}

impl SaveState {
    pub(super) fn of(session: &ResourceEditSession) -> Self {
        match session.status() {
            ResourceEditStatus::Dirty if session.empties_content() => {
                Self::NeedsNameAndInstructions
            }
            ResourceEditStatus::Dirty => Self::Ready,
            ResourceEditStatus::Invalid if session.current_snapshot().name().trim().is_empty() => {
                Self::NeedsNameAndInstructions
            }
            _ => Self::Unavailable,
        }
    }
}

#[derive(IntoElement)]
pub(super) struct DetailHeader {
    pub(super) view: WeakEntity<ResourceDetailView>,
    /// The name heading's focus, where focus goes once a banner's button is gone.
    pub(super) heading_focus: gpui::FocusHandle,
    /// More actions' focus, where a sheet opened from its menu returns focus when it closes.
    pub(super) more_actions_focus: gpui::FocusHandle,
    pub(super) window_drag: WindowDrag,
    pub(super) compact: bool,
    pub(super) kind: ResourceKind,
    pub(super) name: Entity<InputState>,
    pub(super) refreshing: bool,
    /// The latest read of the shown detail failed.
    pub(super) refresh_failed: bool,
    pub(super) edit_status: Option<AnyElement>,
    /// Reading, or editing: the name, description, and body are fields, and Cancel and Save
    /// take the Edit button's place.
    pub(super) edit: EditState,
    pub(super) actions: DetailActions,
}

impl RenderOnce for DetailHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let load_status = load_status(self.refreshing, self.refresh_failed, &self.view);
        let actions = h_flex()
            .items_center()
            .gap_1()
            .children(edit_actions(self.edit, &self.view, cx))
            .child(actions_menu(
                self.actions,
                &self.view,
                &self.more_actions_focus,
                cx,
            ))
            .into_any_element();
        let editing = matches!(self.edit, EditState::Editing { .. });
        let identity = name(
            &self.name,
            editing,
            &self.heading_focus,
            &self.window_drag,
            cx,
        );
        let header = if self.compact {
            compact_header(
                self.kind,
                identity,
                load_status,
                self.edit_status,
                actions,
                &self.view,
                cx,
            )
        } else {
            wide_header(
                self.kind,
                identity,
                load_status,
                self.edit_status,
                actions,
                &self.view,
                cx,
            )
        };
        // The header meets the window's top edge, so its background drags the window.
        self.window_drag
            .apply(div().id("resource-detail-titlebar").child(header))
    }
}

/// The compact details header: back to the library and the actions on the first line, then
/// the kind tile and the name.
fn compact_header(
    kind: ResourceKind,
    identity: AnyElement,
    load_status: Option<AnyElement>,
    edit_status: Option<AnyElement>,
    actions: AnyElement,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    compact_panel_header(
        "resource-detail",
        icon_button(
            "back-to-library",
            "Back to Library",
            IconName::ArrowLeft,
            cx,
        )
        .on_click(emit_on_click(view.clone(), ResourceDetailEvent::Close))
        .into_any_element(),
        Some(
            h_flex()
                .items_center()
                .gap_1()
                .mr(px(-CONTROL_GLYPH_INSET))
                .children(load_status)
                .children(edit_status)
                .child(actions)
                .into_any_element(),
        ),
        kind,
        identity,
        cx,
    )
    .into_any_element()
}

/// The narrow panel's header, shared by the details and the views shown in their place
/// (Version history): it stacks `back` (with `trailing` at the other end) above the kind tile
/// and `title`, so the name keeps the full width. `prefix` names its parts.
pub(super) fn compact_panel_header(
    prefix: &'static str,
    back: AnyElement,
    trailing: Option<AnyElement>,
    kind: ResourceKind,
    title: AnyElement,
    cx: &App,
) -> Stateful<Div> {
    let part = |name: &'static str| format!("{prefix}-{name}");
    let navigation = part("compact-navigation");
    let identity = part("compact-identity");
    // The details' column, so the header's edges are the body's.
    reader_column(true)
        .id(SharedString::from(part("compact-header")))
        .flex()
        .flex_col()
        .flex_none()
        .gap_2()
        .pt_3()
        .pb_3()
        .bg(cx.theme().sidebar)
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .id(SharedString::from(navigation.clone()))
                .debug_selector(move || navigation)
                .w_full()
                .items_center()
                .justify_between()
                .child(back)
                .children(trailing),
        )
        .child(
            h_flex()
                .id(SharedString::from(identity.clone()))
                .debug_selector(move || identity)
                .w_full()
                .items_start()
                .gap_3()
                .child(resource_kind_tile(
                    SharedString::from(part("compact-kind")),
                    kind,
                    false,
                    cx,
                ))
                .child(title),
        )
}

fn wide_header(
    kind: ResourceKind,
    identity: AnyElement,
    load_status: Option<AnyElement>,
    edit_status: Option<AnyElement>,
    actions: AnyElement,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> AnyElement {
    panel_header(
        "resource-detail-header",
        resource_kind_tile("resource-detail-kind", kind, false, cx).into_any_element(),
        identity,
        cx,
    )
    .child(
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .children(load_status)
            .children(edit_status)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(actions)
                    .child(close_button(view, cx)),
            ),
    )
    .into_any_element()
}

/// The panel's header row, shared by the details and the views shown in their place (Version
/// history), so they keep one height, padding, and left edge: `leading` in the kind tile's
/// slot, then `title`. The caller adds the controls on the right.
pub(crate) fn panel_header(
    id: &'static str,
    leading: AnyElement,
    title: AnyElement,
    cx: &App,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_none()
        .gap_3()
        .px(px(PAGE_GUTTER))
        .h(px(RESOURCE_PANEL_HEADER_HEIGHT))
        .items_center()
        .justify_between()
        .bg(cx.theme().sidebar)
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .min_w_0()
                .flex_1()
                .child(
                    // Same size as the kind tile, so the title starts on the same edge.
                    div()
                        .flex()
                        .flex_none()
                        .size_8()
                        .items_center()
                        .justify_center()
                        .child(leading),
                )
                .child(title),
        )
}

/// The panel's title: the Resource's name as a level 2 heading (the panel is a section of the
/// Resources page), in the details' title style.
pub(crate) fn panel_title(
    id: &'static str,
    text: SharedString,
) -> gpui_base::ObservedElement<Stateful<Div>> {
    heading(id, text, 2)
        .debug_selector(move || id.to_owned())
        .flex_1()
        .w_full()
        .min_w(px(0.))
        .truncate()
        .font_semibold()
        .text_lg()
}

/// How far an icon button's glyph sits in from the button's edge. The last control moves out by
/// this much, so its glyph, not its empty box, ends at the gutter.
pub(crate) const CONTROL_GLYPH_INSET: f32 = 9.;

/// Close details, at the right end of the panel's header.
pub(super) fn close_button(view: &WeakEntity<ResourceDetailView>, cx: &App) -> AnyElement {
    icon_button(
        "close-resource-details",
        "Close details",
        IconName::Close,
        cx,
    )
    .mr(px(-CONTROL_GLYPH_INSET))
    .on_click(emit_on_click(view.clone(), ResourceDetailEvent::Close))
    .into_any_element()
}

/// The Resource's name: a heading while reading, a bordered field while Edit is on, which keeps
/// the panel's level 2 heading for screen readers.
fn name(
    name: &Entity<InputState>,
    editing: bool,
    heading_focus: &gpui::FocusHandle,
    window_drag: &WindowDrag,
    cx: &App,
) -> AnyElement {
    if editing {
        return div()
            .flex_1()
            .w_full()
            .min_w(px(0.))
            .id("resource-name-editor")
            .debug_selector(|| "resource-name-editor".to_owned())
            .relative()
            .child(hidden_heading(
                "resource-name-heading",
                name.read(cx).value(),
                2,
            ))
            .child(
                Input::new(name)
                    .aria_label("Resource name")
                    .appearance(true)
                    .font_semibold()
                    .text_lg()
                    .w_full(),
            )
            .into_any_element();
    }
    // `track_focus` prevents default on left mouse down in the bubble phase, which would
    // stop the enclosing titlebar's `WindowDrag` from seeing presses across the stretched
    // heading; applying `window_drag` on the heading itself lets it arm before focus does.
    window_drag
        .apply(panel_title("resource-name", name.read(cx).value()).track_focus(heading_focus))
        .into_any_element()
}

/// The detail is refreshing, or its refresh failed and can be retried: the shared quiet
/// status, since the detail shown stays and a failed read loses nothing.
fn load_status(
    refreshing: bool,
    failed: bool,
    view: &WeakEntity<ResourceDetailView>,
) -> Option<AnyElement> {
    if refreshing {
        return Some(
            RefreshStatus::updating("resource-detail-updating", UPDATING).into_any_element(),
        );
    }
    failed.then(|| {
        refresh_failed(
            "resource-detail-refresh-failed",
            REFRESH_FAILED,
            "resource-detail-refresh-retry",
            emit_on_click(view.clone(), ResourceDetailEvent::RetryDetail),
        )
        .into_any_element()
    })
}

/// Reading: Edit, which turns the name, description, and body into fields. Editing: the two
/// ways to end the edit, Cancel (drop what changed and read again) and Save (make it a version
/// and read again), which waits for a change.
fn edit_actions(
    edit: EditState,
    view: &WeakEntity<ResourceDetailView>,
    cx: &App,
) -> Vec<AnyElement> {
    let save = match edit {
        EditState::Editing { save } => save,
        EditState::Previewing => return Vec::new(),
        EditState::Reading => {
            let view = view.clone();
            return vec![
                toolbar_button("resource-edit-toggle", cx)
                    .label("Edit")
                    .on_click(move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            // Only the selected detail can be edited, never the outgoing stand-in.
                            let selected = view
                                .route
                                .upgrade()
                                .is_some_and(|route| route.read(cx).selected_detail().is_some());
                            if !selected {
                                return;
                            }
                            view.inspector
                                .update(cx, |inspector, cx| inspector.start_editing(window, cx));
                        });
                    })
                    .into_any_element(),
            ];
        }
    };
    let save_shortcut = binding_keystroke(&SaveResource, "Kitling", cx);
    let os = cx.platform_info().os;
    vec![
        toolbar_button("cancel-resource-edit", cx)
            .label("Cancel")
            .on_click(emit_on_click(view.clone(), ResourceDetailEvent::CancelEdit))
            .into_any_element(),
        app_button("save-resource-edit", ButtonRole::Primary)
            .label("Save")
            .disabled(save != SaveState::Ready)
            // The button names this hint as its description.
            .when(save == SaveState::NeedsNameAndInstructions, |button| {
                button.tooltip("Enter a name and instructions to save")
            })
            .when_some(save_shortcut, |button, keystroke| {
                button
                    .aria_keyshortcuts(keystroke.unparse(os))
                    .child(Kbd::new(keystroke).appearance(false))
            })
            .on_click(emit_on_click(view.clone(), ResourceDetailEvent::SaveEdit))
            .into_any_element(),
    ]
}

#[allow(clippy::too_many_lines)] // One flat list, read top to bottom.
fn actions_menu(
    actions: DetailActions,
    view: &WeakEntity<ResourceDetailView>,
    focus: &gpui::FocusHandle,
    cx: &App,
) -> AnyElement {
    let DetailActions {
        kind,
        model_invocation,
        mutation_pending,
        local_path,
        shareable,
        eval,
        turn_off,
        source,
    } = actions;
    let view = view.clone();
    let menu_focus = focus.clone();
    more_actions_button("resource-more-actions", "More actions", cx)
        .track_focus(focus)
        .dropdown_menu(move |menu, _, cx| {
            let emit = |label: SharedString, event: ResourceDetailEvent| {
                view_item(&view, label, move |_, _, cx| cx.emit(event.clone()))
            };
            let menu = if let Some(path) = &local_path {
                menu.item(emit(
                    SHOW_IN_FINDER.into(),
                    ResourceDetailEvent::ShowInFinder,
                ))
                .item(emit(
                    desktop_app::editors::open_with(path, cx).label().into(),
                    ResourceDetailEvent::OpenInEditor,
                ))
                .item(PopupMenuItem::separator())
            } else {
                menu
            };
            let menu = if let Some(enabled) = model_invocation {
                menu.item(
                    emit(
                        "Allow automatic invocation".into(),
                        ResourceDetailEvent::SetModelInvocation(!enabled),
                    )
                    .checked(enabled),
                )
                .item(PopupMenuItem::separator())
            } else {
                menu
            };
            let menu = if let Some(has_eval) = eval {
                menu.item(emit(
                    if has_eval { EDIT_EVAL } else { ADD_EVAL }.into(),
                    ResourceDetailEvent::OpenEvalSheet,
                ))
            } else {
                menu
            };
            let menu = if shareable {
                let share_focus = menu_focus.clone();
                menu.item(view_item(&view, SHARE, move |_, window, cx| {
                    // The sheet returns focus here when it closes.
                    share_focus.focus(window, cx);
                    cx.emit(ResourceDetailEvent::Share);
                }))
            } else {
                menu
            };
            let menu = if shareable || eval.is_some() {
                menu.item(PopupMenuItem::separator())
            } else {
                menu
            };
            let menu = if let Some(source) = &source {
                let menu = match &source.listed_source {
                    Some(name) => menu.item(emit(
                        show_all_from_label(name).into(),
                        ResourceDetailEvent::ShowSourceMembers,
                    )),
                    None => menu,
                };
                let menu = if source.followed == FollowedSource::Git {
                    menu.item(emit(SHOW_SOURCE.into(), ResourceDetailEvent::ShowSource))
                } else {
                    menu
                };
                menu.item(
                    emit(
                        stop_updates_label(kind).into(),
                        ResourceDetailEvent::StopUpdates,
                    )
                    .disabled(mutation_pending),
                )
                .item(PopupMenuItem::separator())
            } else {
                menu
            };
            // Turn off sits just above Delete: the gentler choice beside the final one.
            let menu = if turn_off {
                menu.item(
                    emit(TURN_OFF.into(), ResourceDetailEvent::TurnOff).disabled(mutation_pending),
                )
            } else {
                menu
            };
            menu.item(
                emit(
                    delete_resource_label(kind).into(),
                    ResourceDetailEvent::Delete,
                )
                .disabled(mutation_pending),
            )
        })
        .into_any_element()
}
