//! The detail pane's title row: the Resource's name (a field while Edit is on) with its actions
//! beside it, on the document canvas. It has no bar and no hairline of its own; compact, a back
//! link names the list above it.

use super::{ResourceDetailEvent, ResourceDetailView, emit_on_click};
use crate::actions::SaveResource;
use crate::features::document_canvas::{
    CONTROL_GLYPH_INSET, back_link, canvas_header, canvas_title, canvas_title_row,
    compact_canvas_header,
};
use crate::features::menu::{more_actions_button, view_item};
use crate::features::retry::refresh_failed;
use crate::routes::discover::sources::source_presenters::SHOW_SOURCE;
use crate::routes::paged_query_collection::REFRESH_FAILED;
use crate::routes::resources::resource_presenters::{SHOW_IN_FINDER, TURN_OFF};
use crate::routes::resources::resource_route::detail_view::VERSION_HISTORY_LABEL;
use desktop_app::resource_edit_session::{ResourceEditSession, ResourceEditStatus};
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::hidden_heading::hidden_heading;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::window_drag::WindowDrag;
use domain::resource::ResourceKind;
use gpui::{AnyElement, App, Entity, SharedString, WeakEntity, Window, div, prelude::*, px};
use gpui_component::{
    Disableable as _, IconName, StyledExt as _, h_flex,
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
/// source it follows. A marketplace's Update it there sits on its own row.
#[derive(Clone)]
pub(super) struct DetailActions {
    /// The Resource's kind, which Delete names ("Delete skill").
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

/// More actions → "Delete skill": it names what it deletes, and its sheet follows.
pub(super) fn delete_resource_label(kind: ResourceKind) -> String {
    format!(
        "Delete {}",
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
    Editing { save: SaveState },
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
    /// Compact, the list the back link returns to ("Skills").
    pub(super) back_to: Option<SharedString>,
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
            ));
        let editing = matches!(self.edit, EditState::Editing { .. });
        let identity = name(
            &self.name,
            editing,
            &self.heading_focus,
            &self.window_drag,
            cx,
        );
        let status = h_flex()
            .flex_none()
            .items_center()
            .gap_3()
            .children(load_status)
            .children(self.edit_status);
        let header = match self.back_to {
            Some(list) => compact_canvas_header(
                "resource-detail",
                back_link("back-to-library", list, cx)
                    .on_click(emit_on_click(self.view, ResourceDetailEvent::Close)),
            )
            .child(
                canvas_title_row("resource-detail-compact-identity")
                    .child(identity)
                    .child(status.child(actions.mr(px(-CONTROL_GLYPH_INSET)))),
            ),
            None => canvas_header("resource-detail-header")
                .child(identity)
                .child(status.child(actions.child(close_button(&self.view, cx)))),
        };
        // The header meets the window's top edge, so its background drags the window.
        self.window_drag
            .apply(div().id("resource-detail-titlebar").child(header))
    }
}

/// Close details, at the right end of the title row.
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
        .apply(canvas_title("resource-name", name.read(cx).value()).track_focus(heading_focus))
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

#[expect(clippy::too_many_lines, reason = "One flat list, read top to bottom")]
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
            } else {
                menu
            };
            let menu = menu
                .item(emit(
                    VERSION_HISTORY_LABEL.into(),
                    ResourceDetailEvent::ShowVersionHistory,
                ))
                .item(PopupMenuItem::separator());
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
