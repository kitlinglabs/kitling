//! The detail pane's header: the Resource's kind and name (a field while Edit is on), the
//! refresh and edit status, the actions menu, and the back or close control.

use super::body::reader_column;
use super::{ResourceDetailEvent, ResourceDetailView, emit_on_click};
use crate::actions::SaveResource;
use crate::features::resource_components::kind_tile as resource_kind_tile;
use crate::routes::library::source_presenters::SHOW_SOURCE;
use crate::routes::paged_query_collection::{REFRESH_FAILED, TRY_AGAIN};
use crate::routes::resources::resource_presenters::{
    OPEN_IN_EDITOR, RESOURCE_CONTENT_HORIZONTAL_PADDING_PX, SHOW_IN_FINDER, TURN_OFF,
};
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::RESOURCE_PANEL_HEADER_HEIGHT;
use domain::resource::ResourceKind;
use gpui::{
    AnyElement, App, Div, Entity, Role, SharedString, Stateful, WeakEntity, Window, div,
    prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    Disableable as _, IconName, StyledExt as _,
    button::Button,
    h_flex,
    input::{Input, InputState},
    kbd::Kbd,
    menu::{DropdownMenu as _, PopupMenuItem},
};

/// The status beside a detail that is being read again.
const UPDATING: &str = "Updating";

use crate::routes::library::share_sheet::SHARE;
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
    /// Whether the files are shown; `None` leaves Show files out, because there are none.
    pub(super) files_shown: Option<bool>,
    /// Whether the Resource has a local file or bundle directory on disk for Show in Finder /
    /// Open in Editor.
    pub(super) has_local_files: bool,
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
        crate::routes::library::install_questions_presenters::kind_words(kind).0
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
        crate::routes::library::install_questions_presenters::kind_words(kind).0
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
    /// `can_save`: the edit has a change Save can make a version of.
    Editing {
        can_save: bool,
    },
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
        let editing = self.edit != EditState::Reading;
        let identity = name(&self.name, editing, &self.heading_focus, cx);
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
        .gap_2()
        .pt_3()
        .pb_3()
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
                .child(resource_kind_tile(kind, false, cx))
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
        resource_kind_tile(kind, false, cx).into_any_element(),
        identity,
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
pub(super) fn panel_header(
    id: &'static str,
    leading: AnyElement,
    title: AnyElement,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_none()
        .gap_3()
        .px(px(RESOURCE_CONTENT_HORIZONTAL_PADDING_PX))
        .h(px(RESOURCE_PANEL_HEADER_HEIGHT))
        .items_center()
        .justify_between()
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

/// The panel's title: the Resource's name as a heading, in the details' title style.
pub(super) fn panel_title(
    id: &'static str,
    text: SharedString,
) -> gpui_base::ObservedElement<Stateful<Div>> {
    div()
        .flex_1()
        .w_full()
        .min_w(px(0.))
        .id(id)
        .test_support()
        .debug_selector(move || id.to_owned())
        .role(Role::Heading)
        .aria_label(text.clone())
        .truncate()
        .font_semibold()
        .text_lg()
        .child(text)
}

/// Close details, at the right end of the panel's header.
pub(super) fn close_button(view: &WeakEntity<ResourceDetailView>, cx: &App) -> AnyElement {
    icon_button(
        "close-resource-details",
        "Close details",
        IconName::Close,
        cx,
    )
    .on_click(emit_on_click(view.clone(), ResourceDetailEvent::Close))
    .into_any_element()
}

/// The Resource's name: a heading while reading, a bordered field while Edit is on.
fn name(
    name: &Entity<InputState>,
    editing: bool,
    heading_focus: &gpui::FocusHandle,
    cx: &App,
) -> AnyElement {
    if editing {
        return div()
            .flex_1()
            .w_full()
            .min_w(px(0.))
            .id("resource-name-editor")
            .debug_selector(|| "resource-name-editor".to_owned())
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
    panel_title("resource-name", name.read(cx).value())
        .track_focus(heading_focus)
        .into_any_element()
}

/// The detail is refreshing, or its refresh failed and can be retried: the shared quiet
/// status, since the detail shown stays and a failed read loses nothing.
fn load_status(
    refreshing: bool,
    refresh_failed: bool,
    view: &WeakEntity<ResourceDetailView>,
) -> Option<AnyElement> {
    if refreshing {
        return Some(
            RefreshStatus::updating("resource-detail-updating", UPDATING).into_any_element(),
        );
    }
    refresh_failed.then(|| {
        RefreshStatus::failed(
            "resource-detail-refresh-failed",
            REFRESH_FAILED,
            Button::new("resource-detail-refresh-retry")
                .label(TRY_AGAIN)
                .on_click(emit_on_click(
                    view.clone(),
                    ResourceDetailEvent::RetryDetail,
                )),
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
    let EditState::Editing { can_save } = edit else {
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
            .disabled(!can_save)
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
        files_shown,
        has_local_files,
        shareable,
        eval,
        turn_off,
        source,
    } = actions;
    let view = view.clone();
    let menu_focus = focus.clone();
    toolbar_button("resource-more-actions", cx)
        .track_focus(focus)
        .icon(IconName::Ellipsis)
        .tooltip("More actions")
        .accessibility_label("More actions")
        .dropdown_menu(move |menu, _, _| {
            let menu = if let Some(shown) = files_shown {
                let files_view = view.clone();
                menu.item(
                    PopupMenuItem::new(if shown { "Hide files" } else { "Show files" }).on_click(
                        move |_, _, cx| {
                            let _ = files_view.update(cx, |view, cx| {
                                view.inspector.update(cx, |inspector, cx| {
                                    inspector.set_locations_expanded(!shown, cx);
                                });
                            });
                        },
                    ),
                )
            } else {
                menu
            };
            let menu = if has_local_files {
                let reveal_view = view.clone();
                let open_view = view.clone();
                menu.item(
                    PopupMenuItem::new(SHOW_IN_FINDER).on_click(move |_, _, cx| {
                        let _ = reveal_view
                            .update(cx, |_, cx| cx.emit(ResourceDetailEvent::ShowInFinder));
                    }),
                )
                .item(
                    PopupMenuItem::new(OPEN_IN_EDITOR).on_click(move |_, _, cx| {
                        let _ = open_view
                            .update(cx, |_, cx| cx.emit(ResourceDetailEvent::OpenInEditor));
                    }),
                )
            } else {
                menu
            };
            let menu = if files_shown.is_some() || has_local_files {
                menu.item(PopupMenuItem::separator())
            } else {
                menu
            };
            let menu = if let Some(enabled) = model_invocation {
                let invocation_view = view.clone();
                menu.item(
                    PopupMenuItem::new("Allow automatic invocation")
                        .checked(enabled)
                        .on_click(move |_, _, cx| {
                            let _ = invocation_view.update(cx, |_, cx| {
                                cx.emit(ResourceDetailEvent::SetModelInvocation(!enabled));
                            });
                        }),
                )
                .item(PopupMenuItem::separator())
            } else {
                menu
            };
            let menu = if let Some(has_eval) = eval {
                let eval_view = view.clone();
                menu.item(
                    PopupMenuItem::new(if has_eval { EDIT_EVAL } else { ADD_EVAL }).on_click(
                        move |_, _, cx| {
                            let _ = eval_view
                                .update(cx, |_, cx| cx.emit(ResourceDetailEvent::OpenEvalSheet));
                        },
                    ),
                )
            } else {
                menu
            };
            let menu = if shareable {
                let share_view = view.clone();
                let share_focus = menu_focus.clone();
                menu.item(PopupMenuItem::new(SHARE).on_click(move |_, window, cx| {
                    // The sheet returns focus here when it closes.
                    share_focus.focus(window, cx);
                    let _ = share_view.update(cx, |_, cx| cx.emit(ResourceDetailEvent::Share));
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
                let event_item = |label: SharedString, event: ResourceDetailEvent, disabled| {
                    let view = view.clone();
                    PopupMenuItem::new(label)
                        .disabled(disabled)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |_, cx| cx.emit(event.clone()));
                        })
                };
                let menu = match &source.listed_source {
                    Some(name) => menu.item(event_item(
                        show_all_from_label(name).into(),
                        ResourceDetailEvent::ShowSourceMembers,
                        false,
                    )),
                    None => menu,
                };
                let menu = if source.followed == FollowedSource::Git {
                    menu.item(event_item(
                        SHOW_SOURCE.into(),
                        ResourceDetailEvent::ShowSource,
                        false,
                    ))
                } else {
                    menu
                };
                menu.item(event_item(
                    stop_updates_label(kind).into(),
                    ResourceDetailEvent::StopUpdates,
                    mutation_pending,
                ))
                .item(PopupMenuItem::separator())
            } else {
                menu
            };
            // Turn off sits just above Delete: the gentler choice beside the final one.
            let menu = if turn_off {
                let switch_view = view.clone();
                menu.item(
                    PopupMenuItem::new(TURN_OFF)
                        .disabled(mutation_pending)
                        .on_click(move |_, _, cx| {
                            let _ = switch_view
                                .update(cx, |_, cx| cx.emit(ResourceDetailEvent::TurnOff));
                        }),
                )
            } else {
                menu
            };
            let delete_view = view.clone();
            menu.item(
                PopupMenuItem::new(delete_resource_label(kind))
                    .disabled(mutation_pending)
                    .on_click(move |_, _, cx| {
                        let _ =
                            delete_view.update(cx, |_, cx| cx.emit(ResourceDetailEvent::Delete));
                    }),
            )
        })
        .into_any_element()
}
