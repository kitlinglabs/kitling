//! The Instructions page: the Library's global instruction files beside the inline instruction
//! editor. Opening a file goes to the Resource editor, which settles unsaved changes first and
//! records the file in the [`InstructionsRoute`]; whenever no file is open (the page was just
//! entered, a save or Discard closed the editor), the page opens the one last shown, else the
//! first.

use crate::features::collection_route::{
    PaneLayout, PaneWidths, list_column, pane_toolbar, route_root, split_or_stacked,
};
use crate::features::document_canvas::canvas_header;
use crate::features::retry::load_failed;
use crate::presenters::join_names;
use crate::routes::instructions::instructions_route::{InstructionState, InstructionsRoute};
use crate::routes::library::library_projection::{
    GlobalInstructionSummary, global_instruction_summaries_from_read_model,
};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::{LibrarySessionController, StatusLoad};
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::routes::resource_editor::{
    ResourceEditorBodyView, ResourceEditorHost, ResourceEditorMode,
};
use crate::routes::settings::settings_route::SettingsRoute;
use crate::shell::shell_state::ShellState;
use desktop_app::navigation::Route;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::controls::{segmented_choice, segmented_radio_group};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::list_row::list_row_selection;
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{PAGE_GUTTER, RESOURCE_ROW_HEIGHT, WINDOW_TOOLBAR_HEIGHT};
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, IntoElement, KeyDownEvent, Render, Role,
    SharedString, Subscription, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::notification::Notification;
use gpui_component::resizable::ResizableState;
use gpui_component::{ActiveTheme as _, StyledExt as _, WindowExt as _, h_flex, v_flex};

pub(crate) const INSTRUCTIONS_TITLE: &str = "Instructions";

const INSTRUCTIONS_LOAD_FAILED: &str = "Couldn’t load these instructions";

/// Said when New finds no file to start or open: no enabled harness on this Mac reads
/// instructions.
pub(crate) const NO_HARNESS_FOR_INSTRUCTIONS: &str =
    "Turn on a harness that reads instructions in Settings › Harnesses to write some.";

/// As the Prompts and Contexts lists: resizable, beside the open file.
const INSTRUCTION_PANES: PaneWidths = PaneWidths {
    list: 280.,
    list_min: 200.,
    list_max: 440.,
    detail_min: 380.,
};

pub(crate) struct InstructionsView {
    library: Entity<LibrarySessionController>,
    library_route: Entity<LibraryRoute>,
    settings_route: Entity<SettingsRoute>,
    instructions_route: Entity<InstructionsRoute>,
    shell_state: Entity<ShellState>,
    resource_editor: Option<Entity<ResourceEditorController>>,
    editor_body: Option<Entity<ResourceEditorBodyView>>,
    /// The file last shown, which the page reopens after a save or Discard closes it.
    selected: Option<ResourceId>,
    pane_layout: PaneLayout,
    panel_sizes: Entity<ResizableState>,
    window_drag: WindowDrag,
    focus_handle: FocusHandle,
    /// Where Setup is: before it is confirmed no harness's instructions come in.
    setup_stage: Entity<desktop_app::setup_stage::SetupStageModel>,
    _subscriptions: Vec<Subscription>,
    /// Follows the attached editor's state; replaced when another editor is attached.
    editor_observer: Option<Subscription>,
}

fn entry_harness(entry: &GlobalInstructionSummary) -> Option<HarnessId> {
    entry.harnesses.first().copied()
}

/// "Claude Code, Cursor and Pi": who reads the file.
fn readers_label(entry: &GlobalInstructionSummary) -> String {
    let names = entry
        .harnesses
        .iter()
        .copied()
        .map(runtime::harness_catalog::display_name)
        .collect::<Vec<_>>();
    join_names(&names)
}

/// The enabled harnesses on this Mac that take instructions and read none yet: each can start
/// one.
fn harnesses_without_instructions(
    entries: &[GlobalInstructionSummary],
    settings: &SettingsRoute,
    cx: &App,
) -> Vec<HarnessId> {
    let desired = settings
        .preferences()
        .setup
        .harness_configuration()
        .snapshot();
    let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
        return Vec::new();
    };
    let read_model = supervisor.harness_availability().read(cx).read_model();
    read_model
        .harnesses
        .iter()
        .filter(|observation| {
            observation.detected
                && desired.is_enabled_for_detection(observation.harness, observation.detected)
                && runtime::harness_catalog::supports_kind(
                    observation.harness,
                    ResourceKind::Instruction,
                )
                && !entries
                    .iter()
                    .any(|entry| entry.harnesses.contains(&observation.harness))
        })
        .map(|observation| observation.harness)
        .collect()
}

impl InstructionsView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        settings_route: Entity<SettingsRoute>,
        instructions_route: Entity<InstructionsRoute>,
        shell_state: Entity<ShellState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let library_route = library.read(cx).library_route().clone();
        let panel_sizes = cx.new(|_| ResizableState::default());
        let setup_stage = desktop_app::setup_stage::SetupStageModel::get(cx);
        let subscriptions = vec![
            cx.observe(&setup_stage, |_, _, cx| cx.notify()),
            // Whether the status is still on its way or could not be read.
            cx.observe(&library, |_, _, cx| cx.notify()),
            cx.observe_in(&library_route, window, |this, _, window, cx| {
                this.ensure_open(window, cx);
                cx.notify();
            }),
            // The harnesses turned on decide which can start new instructions.
            cx.observe(&settings_route, |_, _, cx| cx.notify()),
            cx.observe_in(&instructions_route, window, |this, _, window, cx| {
                this.ensure_open(window, cx);
                cx.notify();
            }),
            cx.observe_in(&shell_state, window, |this, _, window, cx| {
                this.ensure_open(window, cx);
            }),
            // The shell caches this view, so a dragged divider must re-render it.
            cx.observe(&panel_sizes, |_, _, cx| cx.notify()),
        ];
        Self {
            library,
            library_route,
            settings_route,
            instructions_route,
            shell_state,
            resource_editor: None,
            editor_body: None,
            selected: None,
            pane_layout: PaneLayout::default(),
            panel_sizes,
            window_drag: WindowDrag::default(),
            focus_handle: cx.focus_handle(),
            setup_stage,
            _subscriptions: subscriptions,
            editor_observer: None,
        }
    }

    pub(crate) fn attach_editor(
        &mut self,
        resource_editor: &Entity<ResourceEditorController>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = resource_editor.read(cx).state().clone();
        let body = cx.new(|cx| {
            ResourceEditorBodyView::new(
                resource_editor.downgrade(),
                &state,
                ResourceEditorMode::EditSheet,
                ResourceEditorHost::InlinePage,
                cx,
            )
        });
        // A save or Discard closes the editor: the page opens its file again.
        self.editor_observer = Some(cx.observe_in(&state, window, |this, _, window, cx| {
            this.ensure_open(window, cx);
            cx.notify();
        }));
        self.resource_editor = Some(resource_editor.clone());
        self.editor_body = Some(body);
        self.ensure_open(window, cx);
        cx.notify();
    }

    pub(crate) fn set_pane_layout(&mut self, layout: PaneLayout, cx: &mut Context<Self>) {
        if self.pane_layout != layout {
            self.pane_layout = layout;
            cx.notify();
        }
    }

    fn entries(&self, cx: &App) -> Vec<GlobalInstructionSummary> {
        global_instruction_summaries_from_read_model(
            self.library_route
                .read(cx)
                .model()
                .library_status_read_model
                .as_deref(),
            None,
        )
    }

    /// The file open, opening, or failed, if any.
    fn shown(&self, cx: &App) -> Option<ResourceId> {
        self.instructions_route
            .read(cx)
            .state()
            .file()
            .map(|file| file.resource_id.clone())
    }

    fn editor_open(&self, cx: &App) -> bool {
        self.resource_editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).intent(cx).is_some())
    }

    /// The entry last shown, else the first.
    fn selected_entry<'a>(
        &self,
        entries: &'a [GlobalInstructionSummary],
    ) -> Option<&'a GlobalInstructionSummary> {
        self.selected
            .as_ref()
            .and_then(|selected| entries.iter().find(|entry| entry.id == *selected))
            .or_else(|| entries.first())
    }

    /// Opens the file last shown, else the first, while the page shows and nothing is open.
    fn ensure_open(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(shown) = self.shown(cx) {
            self.selected = Some(shown);
        }
        let Some(editor) = self.resource_editor.clone() else {
            return;
        };
        if self.shell_state.read(cx).route() != Route::Instructions
            || self.editor_open(cx)
            || self.instructions_route.read(cx).is_active()
        {
            return;
        }
        let entries = self.entries(cx);
        let entry = self.selected_entry(&entries);
        let Some((resource_id, harness)) =
            entry.and_then(|entry| Some((entry.id.clone(), entry_harness(entry)?)))
        else {
            return;
        };
        // Deferred: the observers that call this run inside the editor's own updates.
        window.defer(cx, move |window, cx| {
            editor.update(cx, |editor, cx| {
                if editor.intent(cx).is_none() {
                    editor.open_harness_instruction(harness, resource_id, window, cx);
                }
            });
        });
    }

    fn open(&self, entry: &GlobalInstructionSummary, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(editor), Some(harness)) = (self.resource_editor.clone(), entry_harness(entry))
        else {
            return;
        };
        let resource_id = entry.id.clone();
        editor.update(cx, |editor, cx| {
            editor.open_harness_instruction(harness, resource_id, window, cx);
        });
    }

    fn create(&self, harness: HarnessId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.resource_editor.clone() else {
            return;
        };
        editor.update(cx, |editor, cx| {
            editor.new_harness_instruction(harness, window, cx);
        });
    }

    /// New on this page: instructions for the first enabled harness that reads none. With none
    /// left to start, the file selected (else the first) opens instead; with no file either, a
    /// notice says why nothing opened.
    pub(crate) fn create_for_next_harness(&self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.entries(cx);
        if let Some(harness) =
            harnesses_without_instructions(&entries, self.settings_route.read(cx), cx)
                .first()
                .copied()
        {
            self.create(harness, window, cx);
            return;
        }
        match self.selected_entry(&entries) {
            // Already on screen: nothing to open.
            Some(entry) if self.editor_open(cx) && self.shown(cx).as_ref() == Some(&entry.id) => {}
            Some(entry) => self.open(entry, window, cx),
            None => window.push_notification(Notification::info(NO_HARNESS_FOR_INSTRUCTIONS), cx),
        }
    }

    fn retry(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.resource_editor {
            editor.update(cx, |editor, cx| {
                editor.retry_harness_instruction(window, cx);
            });
        }
    }

    fn step_selection(&self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.entries(cx);
        if entries.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| entries.iter().position(|entry| entry.id == *selected))
            .unwrap_or(0);
        let next = current.saturating_add_signed(step).min(entries.len() - 1);
        if next != current {
            self.open(&entries[next], window, cx);
        }
    }

    /// The list's header, as the Library's: the page's name and how many files it lists.
    fn render_list_header(&self, count: usize, cx: &Context<Self>) -> impl IntoElement {
        self.window_drag.apply(
            h_flex()
                .id("instructions-list-header")
                .flex_none()
                .items_center()
                .gap_2()
                .h(px(WINDOW_TOOLBAR_HEIGHT))
                .px(px(PAGE_GUTTER))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_base()
                        .font_semibold()
                        .whitespace_nowrap()
                        .child(INSTRUCTIONS_TITLE),
                )
                .child(
                    div()
                        .id("instructions-count")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(if count == 1 {
                            "1 file".to_owned()
                        } else {
                            format!("{count} files")
                        })
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(count.to_string()),
                ),
        )
    }

    /// One file, as a Library row: its name, then who reads it; a hairline under every row but
    /// the last.
    fn render_list_row(
        &self,
        entry: &GlobalInstructionSummary,
        rule_below: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let selected = self.selected.as_ref() == Some(&entry.id);
        let readers = readers_label(entry);
        let open_entry = entry.clone();
        list_row_selection(
            SharedString::from(format!("instruction-entry-{}", entry.id.as_str())),
            format!("{}, used by {readers}", entry.title()),
            selected,
            cx,
        )
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .h(px(RESOURCE_ROW_HEIGHT))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open(&open_entry, window, cx);
        }))
        .child(
            v_flex()
                .flex_1()
                .justify_center()
                .min_w_0()
                .px(px(PAGE_GUTTER))
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .truncate()
                        .child(entry.title()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .truncate()
                        .child(readers),
                ),
        )
        .when(rule_below, |this| {
            this.child(
                div()
                    .mx(px(PAGE_GUTTER))
                    .h(px(1.))
                    .flex_none()
                    .bg(cx.theme().border.opacity(0.7)),
            )
        })
    }

    /// The list column, as the Library's beside a Resource's details: a row each with who
    /// reads the file.
    fn render_list(
        &self,
        entries: &[GlobalInstructionSummary],
        missing: &[HarnessId],
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let count = entries.len();
        let header = self.render_list_header(count, cx);
        list_column(header, cx)
            .id("instructions-list-pane")
            .min_h_0()
            .child(
                v_flex()
                    .id("instructions-list")
                    .role(Role::ListBox)
                    .aria_label("Global instructions")
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "up" => this.step_selection(-1, window, cx),
                            "down" => this.step_selection(1, window, cx),
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(
                        entries.iter().enumerate().map(|(index, entry)| {
                            self.render_list_row(entry, index + 1 < count, cx)
                        }),
                    ),
            )
            .when(!missing.is_empty(), |this| {
                this.child(
                    v_flex()
                        .flex_none()
                        .gap_1()
                        .px(px(PAGE_GUTTER))
                        .py_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .children(missing.iter().copied().map(|harness| {
                            let name = runtime::harness_catalog::display_name(harness);
                            app_button(
                                SharedString::from(format!(
                                    "new-instructions-{}",
                                    harness.wire_value()
                                )),
                                ButtonRole::Neutral,
                            )
                            .label(format!("New for {name}"))
                            .w_full()
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.create(harness, window, cx);
                                },
                            ))
                        })),
                )
            })
            .into_any_element()
    }

    fn render_switcher(
        &self,
        entries: &[GlobalInstructionSummary],
        cx: &Context<Self>,
    ) -> impl IntoElement {
        segmented_radio_group("instructions-switcher", "Global instructions", cx).children(
            entries.iter().map(|entry| {
                let open_entry = entry.clone();
                let open = cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                    this.open(&open_entry, window, cx);
                });
                segmented_choice(
                    SharedString::from(format!(
                        "instructions-switcher-option-{}",
                        entry.id.as_str()
                    )),
                    entry.title(),
                    self.selected.as_ref() == Some(&entry.id),
                    false,
                    cx,
                )
                .px_3()
                .py_1()
                .text_sm()
                .on_change(move |_, event, window, cx| open(event, window, cx))
                .child(entry.title())
            }),
        )
    }

    fn render_editor_pane(
        &self,
        entries: &[GlobalInstructionSummary],
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let editor_open = self.editor_open(cx);
        let failed = !editor_open
            && matches!(
                self.instructions_route.read(cx).state(),
                InstructionState::Failed(_)
            );
        let stacked = self.pane_layout == PaneLayout::Stacked;
        v_flex()
            .id("instructions-editor-pane")
            .bg(cx.theme().colors.list)
            .size_full()
            .min_w_0()
            .min_h_0()
            .when(stacked && entries.len() > 1, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .flex_none()
                        .px(px(PAGE_GUTTER))
                        .pt_2()
                        .child(self.render_switcher(entries, cx)),
                )
            })
            .when(editor_open, |this| this.children(self.editor_body.clone()))
            .when(!editor_open, |this| {
                this.child(
                    self.window_drag
                        .apply(canvas_header("instructions-pane-titlebar")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .px(px(PAGE_GUTTER))
                        .pb_4()
                        .when(failed, |this| {
                            this.child(load_failed(
                                "instructions-error",
                                INSTRUCTIONS_LOAD_FAILED,
                                "retry-instructions",
                                cx.listener(|this, _, window, cx| this.retry(window, cx)),
                            ))
                        })
                        .when(!failed, |this| {
                            this.child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Loading instructions"),
                            )
                        }),
                )
            })
    }

    /// In place of the page while the Library's status is not here: what it lists is unknown.
    fn render_unread(load: StatusLoad, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let content = match load {
            StatusLoad::Loaded => return None,
            StatusLoad::Loading => {
                loading_panel("instructions-loading", "Loading instructions", cx).into_any_element()
            }
            StatusLoad::Failed { .. } => load_failed(
                "instructions-status-error",
                INSTRUCTIONS_LOAD_FAILED,
                "retry-instructions-status",
                cx.listener(|this, _, window, cx| {
                    this.library
                        .update(cx, |library, cx| library.reload(window, cx));
                }),
            )
            .into_any_element(),
        };
        Some(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .p(px(PAGE_GUTTER))
                .child(content)
                .into_any_element(),
        )
    }

    fn render_empty(&self, missing: &[HarnessId], cx: &Context<Self>) -> impl IntoElement {
        let first = missing.first().copied();
        let page = div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .p_6();
        // Before Setup is confirmed no harness's instructions came in, and a global one is made
        // for a harness: only finishing Setup helps.
        if let Some((title, description)) =
            crate::presenters::setup_empty_copy(self.setup_stage.read(cx).stage(), true)
        {
            return page.child(
                EmptyState::new("instructions-empty", title, description).action(
                    app_button("instructions-finish-setup", ButtonRole::Primary)
                        .label(crate::presenters::FINISH_SETUP)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::actions::ShowSetup), cx);
                        }),
                ),
            );
        }
        // With no harness on there is none to write instructions for.
        if self.setup_stage.read(cx).stage() == desktop_app::setup_stage::SetupStage::LibraryOnly {
            return page.child(
                EmptyState::new(
                    "instructions-empty",
                    crate::presenters::NO_HARNESS_CHOSEN,
                    "Global instructions belong to an AI harness and load in every session.",
                )
                .action(
                    app_button("instructions-choose-harnesses", ButtonRole::Primary)
                        .label(crate::presenters::CHOOSE_HARNESSES)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::actions::ChooseHarnesses), cx);
                        }),
                ),
            );
        }
        page.child(
            EmptyState::new(
                "instructions-empty",
                "No global instructions yet",
                "Global instructions load at the start of every session, in every project.",
            )
            .when_some(first, |this, harness| {
                this.action(
                    app_button("new-instructions", ButtonRole::Primary)
                        .label(format!(
                            "New for {}",
                            runtime::harness_catalog::display_name(harness)
                        ))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.create(harness, window, cx);
                        })),
                )
            }),
        )
    }
}

impl Focusable for InstructionsView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for InstructionsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.entries(cx);
        let missing = harnesses_without_instructions(&entries, self.settings_route.read(cx), cx);
        // A file open, opening, or new shows even with nothing to list it yet.
        let busy = self.editor_open(cx) || self.instructions_route.read(cx).is_active();
        let route = route_root(
            "instructions-route",
            "instructions-heading",
            INSTRUCTIONS_TITLE,
        )
        .bg(cx.theme().background);
        if entries.is_empty() && !busy {
            return route
                .flex_col()
                .child(
                    pane_toolbar(
                        &self.window_drag,
                        Some(div().text_base().font_semibold().child(INSTRUCTIONS_TITLE)),
                        div(),
                    )
                    .border_b_1()
                    .border_color(cx.theme().border),
                )
                .child(
                    Self::render_unread(self.library.read(cx).status_load(cx), cx)
                        .unwrap_or_else(|| self.render_empty(&missing, cx).into_any_element()),
                )
                .into_any_element();
        }
        if entries.is_empty() {
            return route
                .child(self.render_editor_pane(&entries, cx))
                .into_any_element();
        }
        split_or_stacked(
            route,
            self.pane_layout,
            true,
            "instruction-panes",
            &self.panel_sizes,
            INSTRUCTION_PANES,
            || self.render_list(&entries, &missing, cx),
            || self.render_editor_pane(&entries, cx).into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_names_every_harness_that_reads_it() {
        let Ok(id) = ResourceId::try_new("res_1".to_owned()) else {
            panic!("a valid id");
        };
        let entry = GlobalInstructionSummary {
            bundle_digest: String::new(),
            id,
            filename: "AGENTS.md".into(),
            harnesses: vec![HarnessId::Codex, HarnessId::Cursor, HarnessId::Pi],
            delivered_as: vec![(HarnessId::Codex, "AGENTS.md".to_owned())],
        };
        assert_eq!(readers_label(&entry), "Codex, Cursor and Pi");
        assert_eq!(entry_harness(&entry), Some(HarnessId::Codex));
    }
}
