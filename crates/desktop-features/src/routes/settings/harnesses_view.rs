//! Harness configuration presented as a Settings page: every built-in harness on this Mac (full
//! and skills-only alike, each with the same switch), those not installed, and the harnesses the
//! person added.

use crate::actions::ShowSetup;
use crate::features::harness_icons::icon as harness_icon;
use crate::features::harness_install::install_link;
use crate::features::menu::{more_actions_button, view_item};
use crate::features::retry::load_failed;
use crate::features::settings_layout::SettingsGroup;
use crate::features::setup_undo::SetupUndoView;
use crate::routes::discover::install::harness_plugins::HarnessPlugins;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::paged_query_collection::LOAD_FAILED_DESCRIPTION;
use crate::routes::settings::add_harness_sheet::{AddHarnessEvent, AddHarnessSheet, SHEET_WIDTH};
use crate::routes::settings::harness_presenters::{
    self as copy, ADD_A_HARNESS, ADD_A_HARNESS_DETAIL, ADD_HARNESS, CANCEL, EDIT, NOT_INSTALLED,
    ON_THIS_MAC, ON_THIS_MAC_DETAIL, REMOVE, REMOVE_DETAIL, REMOVED_WAITS, RESTART_NOW, YOUR_OWN,
};
use crate::routes::settings::help_presenters::SHOW_IN_FINDER;
use crate::routes::settings::settings_route::SettingsRoute;
use desktop_app::library_session::LibraryWatchStatus;
use desktop_app::library_status::library_watch_needs_retry;
use desktop_app::supervisor::{ApplicationSupervisor, HarnessAvailability};
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, disclosure_button, quiet_open_button,
};
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::notice::Notice;
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::{Tone, status_line};
use domain::harness::HarnessId;
use domain::resource::ResourceKind;
use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
use engine::plugin_provision::UnfollowableReason;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, Role, SharedString, Subscription, Task, Window,
    div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, WindowExt as _, alert::Alert,
    collapsible::Collapsible, h_flex, menu::DropdownMenu as _, notification::Notification,
    separator::Separator, switch::Switch, v_flex,
};
use runtime::custom_harness::{self, CustomHarness};

const NOT_FOUND: &str = "Not found";

/// Said once above the list while no AI harness is on this Mac, instead of on every row.
/// Detection looks for each harness's own folder, which it makes when first opened.
pub(crate) const NONE_FOUND_NOTE: &str =
    "No AI harness on this Mac yet. Install one and open it once.";

const LOAD_FAILED: &str = "Couldn’t check your harnesses";

const USE_NEW_FOLDER: &str = "Use new folder";

const KEEP_PREVIOUS_FOLDER: &str = "Keep previous";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StatusLoad {
    Loading,
    Loaded,
    Failed { retryable: bool },
}

const fn spec_status(detected: bool, enabled: bool) -> &'static str {
    match (detected, enabled) {
        (true, _) => "Enabled by its spec file",
        (false, true) => "Not detected on this Mac",
        (false, false) => NOT_FOUND,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HarnessesEvent {
    OpenInstructions(HarnessId),
}

pub(crate) struct HarnessesView {
    settings_route: Entity<SettingsRoute>,
    library: Entity<LibrarySessionController>,
    harness_availability: Option<Entity<HarnessAvailability>>,
    status: StatusLoad,
    /// Each harness's instructions file name, read again whenever the Library notifies.
    instruction_files: Vec<(HarnessId, String)>,
    plugins: Entity<HarnessPlugins>,
    /// The harnesses whose plugin details disclosure is open.
    plugin_details_open: Vec<HarnessId>,
    /// Each harness's plugins not in the Library, grouped once per plugins report.
    plugin_details: Vec<(HarnessId, Vec<copy::PluginDetailGroup>)>,
    /// Every known Harness and the skipped spec files, read once by the shell and shared with
    /// Setup rather than read on every render.
    catalog: std::sync::Arc<engine::harness_catalog::HarnessCatalog>,
    custom: Vec<CustomHarness>,
    custom_load: Option<Task<()>>,
    changed: Vec<HarnessId>,
    removed: Vec<HarnessId>,
    sheet: Option<(Entity<AddHarnessSheet>, Subscription)>,
    sheet_dialog: Option<crate::shell::native_sheet::NativeSheetHandle>,
    others_open: bool,
    undo: Entity<SetupUndoView>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HarnessesEvent> for HarnessesView {}

impl HarnessesView {
    pub(crate) fn new(
        library: &Entity<LibrarySessionController>,
        settings_route: Entity<SettingsRoute>,
        plugins: Entity<HarnessPlugins>,
        catalog: std::sync::Arc<engine::harness_catalog::HarnessCatalog>,
        cx: &mut Context<Self>,
    ) -> Self {
        let library_status = library.read(cx).library_route().read(cx).status().clone();
        let harness_availability = cx
            .try_global::<ApplicationSupervisor>()
            .map(|supervisor| supervisor.harness_availability().clone());
        let mut subscriptions = vec![
            cx.observe(&library_status, |this, _, cx| this.observe_status(cx)),
            cx.observe(library, |this, _, cx| this.observe_status(cx)),
            cx.observe(&settings_route, |_, _, cx| cx.notify()),
        ];
        if let Some(availability) = &harness_availability {
            subscriptions.push(cx.observe(availability, |_, _, cx| cx.notify()));
        }
        subscriptions.push(cx.observe(&plugins, |this, plugins, cx| {
            this.plugin_details = Self::plugin_details(&plugins, cx);
            cx.notify();
        }));
        let undo = cx.new(|cx| SetupUndoView::new(library.clone(), cx));
        subscriptions.push(cx.observe(&undo, |_, _, cx| cx.notify()));
        let mut view = Self {
            status: Self::status_load(library, cx),
            instruction_files: Self::read_instruction_files(library, cx),
            library: library.clone(),
            harness_availability,
            settings_route,
            plugin_details: Self::plugin_details(&plugins, cx),
            plugins,
            plugin_details_open: Vec::new(),
            catalog,
            custom: Vec::new(),
            custom_load: None,
            changed: Vec::new(),
            removed: Vec::new(),
            sheet: None,
            sheet_dialog: None,
            others_open: false,
            undo,
            _subscriptions: subscriptions,
        };
        view.load_custom(cx);
        view
    }

    fn plugin_details(
        plugins: &Entity<HarnessPlugins>,
        cx: &App,
    ) -> Vec<(HarnessId, Vec<copy::PluginDetailGroup>)> {
        plugins.read(cx).report().map_or_else(Vec::new, |report| {
            report
                .harnesses
                .iter()
                .map(|(harness, summary)| (*harness, copy::plugin_detail_groups(summary)))
                .filter(|(_, groups)| !groups.is_empty())
                .collect()
        })
    }

    fn load_custom(&mut self, cx: &Context<Self>) {
        let Some(directory) = desktop_app::host::Host::get(cx).harness_specs else {
            return;
        };
        self.custom_load = Some(cx.spawn(async move |view, cx| {
            let custom = cx
                .background_spawn(async move { custom_harness::list(&directory) })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.custom = custom;
                cx.notify();
            });
        }));
    }

    fn open_sheet(
        &mut self,
        editing: Option<CustomHarness>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet.is_some() {
            return;
        }
        let home = cx
            .try_global::<ApplicationSupervisor>()
            .and_then(|supervisor| supervisor.handle().harness_home());
        let directory = desktop_app::host::Host::get(cx).harness_specs;
        let editing_id = editing.as_ref().map(|editing| editing.harness);
        let others = self
            .custom
            .iter()
            .filter(|other| Some(other.harness) != editing_id)
            .cloned()
            .collect();
        let title = SharedString::from(copy::sheet_title(
            editing.as_ref().map(|editing| editing.draft.name.as_str()),
        ));
        let view = cx.weak_entity();
        let spec = crate::shell::native_sheet::NativeSheetSpec::without_body(
            move |_| title.clone(),
            gpui::size(px(SHEET_WIDTH), px(390.)),
        )
        .id("add-harness-sheet")
        .min_size(gpui::size(px(420.), px(340.)))
        .resizable(true)
        .scrollable_body(true)
        // Return in a field never saves: Add harness takes a click.
        .on_ok(|_, _| false);
        // Opened first, its fields made in its own window: they show their caret there. A sheet
        // that cannot open leaves nothing open behind it.
        let opened = crate::shell::native_sheet::open_native_sheet_with(
            window,
            cx,
            spec,
            move |spec, sheet_window, cx| {
                let sheet = cx.new(|cx| {
                    AddHarnessSheet::new(editing, others, home, directory, sheet_window, cx)
                });
                let footer_body = sheet.clone();
                let cancel_view = view.clone();
                let spec = spec
                    .body_view(sheet.clone())
                    .footer(move |_, cx| AddHarnessSheet::footer(&footer_body, cx))
                    .on_cancel(move |_, cx| {
                        let _ = cancel_view.update(cx, |view, cx| {
                            view.sheet = None;
                            view.sheet_dialog = None;
                            cx.notify();
                        });
                        true
                    })
                    // However it closed (its window went with it), it is no longer open here.
                    .on_close(move |closed, cx| {
                        let _ = view.update(cx, |view, cx| view.sheet_closed(closed, cx));
                    });
                (spec, sheet)
            },
        );
        let (dialog, sheet) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                tracing::warn!(%error, "the harness sheet could not open");
                return;
            }
        };
        let subscription =
            cx.subscribe_in(&sheet, window, |view, _, event, window, cx| match event {
                AddHarnessEvent::Saved { harness, added } => {
                    view.sheet_saved(harness.clone(), *added, window, cx);
                }
            });
        self.sheet_dialog = Some(dialog);
        self.sheet = Some((sheet, subscription));
        cx.notify();
    }

    /// The sheet's window closed: unless another sheet opened since, nothing is open here.
    fn sheet_closed(&mut self, closed: gpui::AnyWindowHandle, cx: &mut Context<Self>) {
        if self
            .sheet_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.window_handle() == closed)
        {
            self.sheet = None;
            self.sheet_dialog = None;
            cx.notify();
        }
    }

    fn sheet_saved(
        &mut self,
        harness: CustomHarness,
        added: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.sheet_dialog.take() {
            dialog.close(cx);
        }
        self.sheet = None;
        if !added && !self.changed.contains(&harness.harness) {
            self.changed.push(harness.harness);
        }
        crate::shell::native_sheet::push_host_notification(
            window,
            Notification::success(copy::saved_notice(&harness.draft.name, added)),
            cx,
        );
        if let Some(saved) = self
            .custom
            .iter_mut()
            .find(|saved| saved.harness == harness.harness)
        {
            *saved = harness;
        } else {
            self.custom.push(harness);
            self.custom
                .sort_by(|left, right| left.file.cmp(&right.file));
        }
        cx.notify();
    }

    fn remove_custom(harness: CustomHarness, window: &mut Window, cx: &mut Context<Self>) {
        let name = harness.draft.name.clone();
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            &copy::remove_prompt(&name),
            Some(REMOVE_DETAIL),
            &[
                gpui::PromptButton::cancel(CANCEL),
                gpui::PromptButton::ok(REMOVE),
            ],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            if !matches!(confirmation.await, Ok(1)) {
                return;
            }
            let file = harness.clone();
            let removed = cx
                .background_spawn(async move { custom_harness::remove(&file) })
                .await;
            let _ = view.update_in(cx, |view, window, cx| match removed {
                Ok(()) => {
                    view.custom.retain(|saved| saved.harness != harness.harness);
                    if view.catalog.ids().any(|loaded| loaded == harness.harness)
                        && !view.removed.contains(&harness.harness)
                    {
                        view.removed.push(harness.harness);
                    }
                    window
                        .push_notification(Notification::success(copy::removed_notice(&name)), cx);
                    cx.notify();
                }
                Err(error) => window.push_notification(
                    Notification::error(format!("Couldn’t remove {name}: {error}")),
                    cx,
                ),
            });
        })
        .detach();
    }

    fn observe_status(&mut self, cx: &mut Context<Self>) {
        let status = Self::status_load(&self.library, cx);
        let instruction_files = Self::read_instruction_files(&self.library, cx);
        if self.status != status || self.instruction_files != instruction_files {
            self.status = status;
            self.instruction_files = instruction_files;
            cx.notify();
        }
    }

    fn status_load(library: &Entity<LibrarySessionController>, cx: &gpui::App) -> StatusLoad {
        let library = library.read(cx);
        if library
            .library_route()
            .read(cx)
            .model()
            .library_status_read_model
            .is_some()
        {
            return StatusLoad::Loaded;
        }
        match library.session().read(cx).status() {
            status @ LibraryWatchStatus::Error(_) => StatusLoad::Failed {
                retryable: library_watch_needs_retry(status),
            },
            _ => StatusLoad::Loading,
        }
    }

    fn harness_observation(
        harness: HarnessId,
        read_model: &HarnessConfigurationReadModel,
    ) -> Option<&DeviceHarnessState> {
        read_model
            .harnesses
            .iter()
            .find(|observation| observation.harness == harness)
    }

    /// Saves a confirmed choice of `enabled_harnesses`, with every harness in `detected_mask` (the
    /// ones listed on this Mac) recorded as offered.
    fn apply_harness_configuration(
        &self,
        enabled_harnesses: &[HarnessId],
        detected_mask: u16,
        notification: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let change = desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
            confirmed: true,
            enabled_mask: engine::harness_catalog::harnesses_to_mask(
                enabled_harnesses.iter().copied(),
            ),
            offered_mask: detected_mask,
        };
        let saved = self
            .settings_route
            .update(cx, |settings, cx| settings.change_setup(change, cx));
        // The setup write runs in the background; the Harness configuration applies once it
        // is saved.
        cx.spawn_in(window, async move |view, cx| {
            let result = saved.await;
            let _ = view.update_in(cx, |_, window, cx| match result {
                Ok(()) => window.push_notification(Notification::success(notification), cx),
                Err(error) => window.push_notification(
                    Notification::error(crate::presenters::preference_error_message(&error)),
                    cx,
                ),
            });
        })
        .detach();
    }

    fn enable_automatic_checks(&self, cx: &mut Context<Self>) {
        self.settings_route.update(cx, |settings, cx| {
            settings.set_automatic_source_checks(true, cx);
        });
    }

    fn set_harness_enabled(
        &self,
        harness: HarnessId,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Enablement starts from the desired setup preferences, which a toggle updates at once:
        // the supervisor applies a toggle only after its background write settles, so two quick
        // toggles would otherwise both start from the older configuration.
        let desired = desktop_app::preference_writer::load_setup(cx)
            .0
            .harness_configuration()
            .snapshot();
        let (detected, detected_mask, mut enabled_harnesses) = {
            let read_model = cx
                .global::<ApplicationSupervisor>()
                .harness_availability()
                .read(cx)
                .read_model();
            (
                Self::harness_observation(harness, read_model)
                    .is_some_and(|observation| observation.detected),
                engine::harness_catalog::harnesses_to_mask(
                    read_model
                        .harnesses
                        .iter()
                        .filter(|observation| observation.detected)
                        .map(|observation| observation.harness),
                ),
                read_model
                    .harnesses
                    .iter()
                    .filter(|observation| {
                        desired.is_enabled_for_detection(observation.harness, observation.detected)
                    })
                    .map(|observation| observation.harness)
                    .collect::<Vec<_>>(),
            )
        };
        // Turned on before Setup was confirmed, the harness finishes Setup.
        let finishes_setup = enabled && !desired.confirmed;
        if enabled && !detected {
            window.push_notification(
                Notification::info(format!(
                    "{} is not detected on this Mac yet.",
                    runtime::harness_catalog::display_name(harness)
                )),
                cx,
            );
            return;
        }
        let was_enabled = enabled_harnesses.contains(&harness);
        if was_enabled == enabled {
            return;
        }
        if enabled {
            enabled_harnesses.push(harness);
        } else {
            enabled_harnesses.retain(|candidate| *candidate != harness);
        }
        enabled_harnesses.sort();
        let harness_name = runtime::harness_catalog::display_name(harness);
        self.apply_harness_configuration(
            &enabled_harnesses,
            detected_mask,
            if enabled {
                format!("{harness_name} enabled. Library Resources will stay available there.")
            } else {
                format!("{harness_name} disabled. Existing files were left in place.")
            },
            window,
            cx,
        );
        if finishes_setup {
            drop(self.settings_route.update(cx, |settings, cx| {
                settings.change_setup(
                    desktop_app::preference_writer::SetupPreferenceChange::Completed,
                    cx,
                )
            }));
            self.library
                .update(cx, |library, cx| library.finish_setup_outside(window, cx));
        }
    }

    /// Until Setup is confirmed: no harness is chosen yet, and Finish setup opens Setup.
    fn render_setup_notice() -> AnyElement {
        Notice::new("harness-setup-notice", copy::NO_HARNESSES_CHOSEN)
            .action(
                app_button("harness-finish-setup", ButtonRole::Primary)
                    .label(copy::FINISH_SETUP)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowSetup), cx)),
            )
            .into_any_element()
    }

    /// The instructions file the harness reads, by name, opening it on the Instructions page.
    fn harness_instructions_button(
        harness: HarnessId,
        file_name: Option<String>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let harness_name = runtime::harness_catalog::display_name(harness);
        quiet_open_button(
            gpui::SharedString::from(format!(
                "open-harness-instructions-{}",
                harness.wire_value()
            )),
            file_name.unwrap_or_else(|| "Instructions".to_owned()),
            cx,
        )
        .accessibility_label(format!("Instructions for {harness_name}"))
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.emit(HarnessesEvent::OpenInstructions(harness));
        }))
    }

    /// The row's plain description; a missing harness's warning is drawn on its own.
    fn row_status(
        harness: HarnessId,
        detected: bool,
        enabled: bool,
        folder: Option<&str>,
    ) -> Option<String> {
        let skills_only = harness.is_skills_only();
        if !harness.is_built_in() {
            Some(spec_status(detected, enabled).to_owned())
        } else if detected {
            Some(copy::installed_status(enabled, folder, skills_only))
        } else if enabled {
            None
        } else {
            copy::not_installed_status(skills_only)
        }
    }

    fn turn_off_button(harness: HarnessId, cx: &Context<Self>) -> impl IntoElement {
        let harness_name = runtime::harness_catalog::display_name(harness);
        app_button(
            SharedString::from(format!("turn-off-harness-{}", harness.wire_value())),
            ButtonRole::Neutral,
        )
        .label(copy::TURN_OFF)
        .accessibility_label(format!("{} {harness_name}", copy::TURN_OFF))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.set_harness_enabled(harness, false, window, cx);
        }))
    }

    fn harness_switch(
        harness: HarnessId,
        detected: bool,
        enabled: bool,
        spec_controlled: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let harness_name = runtime::harness_catalog::display_name(harness);
        Switch::new(format!("enable-harness-{harness:?}"))
            .checked(enabled)
            .accessibility_label(format!("Use {harness_name}"))
            .disabled(spec_controlled || (!detected && !enabled))
            .tooltip(if detected {
                format!("Enable or disable {harness_name} on this Mac")
            } else if enabled {
                format!("Disable {harness_name} while it is not detected")
            } else {
                format!("{harness_name} is not on this Mac")
            })
            .on_click(cx.listener(move |this, enabled: &bool, window, cx| {
                this.set_harness_enabled(harness, *enabled, window, cx);
            }))
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "one row reads the catalog, the harness state, the Library's files and plugins"
    )]
    fn render_harness_settings_row(
        harness: HarnessId,
        instruction_file: Option<String>,
        catalog: &engine::harness_catalog::HarnessCatalog,
        availability: &HarnessAvailability,
        broken_links: &[(std::path::PathBuf, usize)],
        plugins: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let read_model = availability.read_model();
        let observation = Self::harness_observation(harness, read_model);
        let detected = observation.is_some_and(|observation| observation.detected);
        let enabled = observation.is_some_and(|observation| observation.enabled);
        let harness_name = runtime::harness_catalog::display_name(harness);
        // A custom Harness is enabled by its spec file, so it has no switch of its own.
        let spec_controlled = !harness.is_built_in();
        let skills_only = harness.is_skills_only();
        let folder = crate::presenters::harness_folder_line(harness, read_model);
        // A built-in still on but gone from this Mac: a warning and Turn off, no switch.
        let missing = !spec_controlled
            && observation.is_some_and(|observation| availability.is_missing(observation));
        let status = Self::row_status(harness, detected, enabled, folder.as_deref());
        // Only a spec written by hand keeps its folder on a line of its own: a built-in's is
        // its status.
        let folder = folder.filter(|_| detected && spec_controlled);
        let switch = Self::harness_switch(harness, detected, enabled, spec_controlled, cx);
        let still_gets_skills =
            crate::presenters::still_gets_skills_line(harness, catalog, read_model);
        let has_controls = detected || enabled || spec_controlled;
        // Spelled from the home the harnesses are read from, as the harness's folder is.
        let home = crate::routes::resources::resource_presenters::display_home(cx);
        let broken =
            crate::presenters::broken_link_lines(harness, read_model, broken_links, |path| {
                crate::routes::resources::resource_presenters::home_shortened(
                    &path.to_string_lossy(),
                    home.as_deref(),
                )
            });
        let install_url = catalog
            .harnesses
            .iter()
            .find(|entry| entry.harness == harness)
            .and_then(|entry| entry.install_url)
            .filter(|_| !has_controls);
        // Only one that is on links its instructions, and only if its spec takes any.
        let instructions = (enabled
            && (detected || spec_controlled)
            && runtime::harness_catalog::supports_kind(harness, ResourceKind::Instruction))
        .then(|| Self::harness_instructions_button(harness, instruction_file, cx));
        let row = SettingRow::new(
            SharedString::from(format!("harness-settings-row-{}", harness.wire_value())),
            harness_name,
        )
        .leading(Self::mark(harness, cx))
        .when_some(status, SettingRow::described)
        .when(missing, |row| {
            let line = copy::missing_status(skills_only);
            row.accessibility_description(line.clone())
                .description(status_line(
                    SharedString::from(format!("harness-missing-{}", harness.wire_value())),
                    line,
                    Tone::Warning,
                    IconName::TriangleAlert,
                    cx,
                ))
        })
        // A harness not on this Mac has nothing to switch on and no instructions file yet: its
        // row offers only the way to get it.
        .field(
            h_flex()
                .items_center()
                .gap_3()
                .children(instructions)
                .when(missing, |this| {
                    this.child(Self::turn_off_button(harness, cx))
                })
                .when(has_controls && !missing, |this| this.child(switch))
                .children(install_url.map(|url| install_link("settings", harness, url))),
        );
        let note = |id: String, line: String| Self::note(id, line, cx);
        v_flex()
            .child(row)
            .when_some(folder, |this, line| {
                this.child(note(
                    format!("harness-folder-{}", harness.wire_value()),
                    line,
                ))
            })
            .when_some(still_gets_skills, |this, line| {
                this.child(note(
                    format!("harness-still-gets-skills-{}", harness.wire_value()),
                    line,
                ))
            })
            // What Kitling did with the plugins the harness loads.
            .children(plugins)
            // Links the last check skipped, by folder, with the folder to fix them in.
            .children(
                broken
                    .into_iter()
                    .enumerate()
                    .map(|(index, (line, folder))| {
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(note(
                                format!("harness-broken-links-{}-{index}", harness.wire_value()),
                                line.clone(),
                            ))
                            .child(
                                app_button(
                                    SharedString::from(format!(
                                        "harness-broken-links-show-{}-{index}",
                                        harness.wire_value()
                                    )),
                                    ButtonRole::Neutral,
                                )
                                .label(SHOW_IN_FINDER)
                                .accessibility_label(format!("{SHOW_IN_FINDER}: {line}"))
                                .on_click(move |_, _, cx| cx.reveal_path(&folder)),
                            )
                    }),
            )
    }

    fn mark(harness: HarnessId, cx: &Context<Self>) -> impl IntoElement {
        div()
            .size_8()
            .rounded_lg()
            .flex()
            .items_center()
            .justify_center()
            .bg(cx.theme().secondary)
            .child(harness_icon(harness, cx.theme().mode.is_dark()))
    }

    fn note(id: String, line: String, cx: &Context<Self>) -> impl IntoElement + use<> {
        div()
            .id(SharedString::from(id))
            .test_support()
            .role(Role::Note)
            .aria_label(line.clone())
            .pl(px(44.))
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(line)
    }

    fn render_custom_row(&self, harness: &CustomHarness, cx: &Context<Self>) -> AnyElement {
        let id = harness.harness.wire_value();
        let waits = !self.catalog.ids().any(|loaded| loaded == harness.harness)
            || self.changed.contains(&harness.harness)
            || self.removed.contains(&harness.harness);
        let name = harness.draft.name.clone();
        let edit = harness.clone();
        let remove = harness.clone();
        let view = cx.weak_entity();
        let more = more_actions_button(
            SharedString::from(format!("harness-more-{id}")),
            copy::more_actions_label(&name),
            cx,
        )
        .dropdown_menu(move |popup, _: &mut Window, _| {
            let (edit, remove) = (edit.clone(), remove.clone());
            popup
                .min_w(px(160.))
                .item(view_item(&view, EDIT, move |view, window, cx| {
                    view.open_sheet(Some(edit.clone()), window, cx);
                }))
                .item(view_item(&view, REMOVE, move |_, window, cx| {
                    Self::remove_custom(remove.clone(), window, cx);
                }))
        });
        SettingRow::new(
            SharedString::from(format!("harness-settings-row-{id}")),
            name,
        )
        .leading(Self::mark(harness.harness, cx))
        .described(copy::your_own_description(
            &harness.draft.skills_folder,
            waits,
        ))
        .field(
            h_flex()
                .items_center()
                .gap_2()
                .when(waits, |this| this.child(Self::restart_button(id, cx)))
                .child(more),
        )
        .into_any_element()
    }

    fn render_removed_row(harness: HarnessId, cx: &Context<Self>) -> AnyElement {
        let id = harness.wire_value();
        SettingRow::new(
            SharedString::from(format!("harness-settings-row-{id}")),
            runtime::harness_catalog::display_name(harness),
        )
        .leading(Self::mark(harness, cx))
        .described(REMOVED_WAITS)
        .field(Self::restart_button(id, cx))
        .into_any_element()
    }

    fn restart_button(id: &str, cx: &Context<Self>) -> impl IntoElement {
        app_button(
            SharedString::from(format!("harness-restart-{id}")),
            ButtonRole::Neutral,
        )
        .label(RESTART_NOW)
        .on_click(cx.listener(|_, _, _, cx| cx.restart()))
    }

    fn render_your_own(
        &self,
        availability: &HarnessAvailability,
        broken_links: &[(std::path::PathBuf, usize)],
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let listed = self
            .custom
            .iter()
            .map(|harness| self.render_custom_row(harness, cx));
        let loaded = self
            .catalog
            .ids()
            .filter(|harness| {
                !harness.is_built_in() && !self.custom.iter().any(|saved| saved.harness == *harness)
            })
            .map(|harness| {
                if self.removed.contains(&harness) {
                    Self::render_removed_row(harness, cx)
                } else {
                    Self::render_harness_settings_row(
                        harness,
                        self.instruction_file(harness),
                        &self.catalog,
                        availability,
                        broken_links,
                        None,
                        cx,
                    )
                    .into_any_element()
                }
            });
        let add = SettingRow::new("harness-add-row", ADD_A_HARNESS)
            .leading(
                div()
                    .size_8()
                    .rounded_lg()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(cx.theme().secondary)
                    .child(Icon::new(IconName::Plus).text_color(cx.theme().muted_foreground)),
            )
            .described(ADD_A_HARNESS_DETAIL)
            .field(
                app_button("harness-add", ButtonRole::Neutral)
                    .label(ADD_HARNESS)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.open_sheet(None, window, cx);
                    })),
            )
            .into_any_element();
        let rows = listed.chain(loaded).chain([add]).collect::<Vec<_>>();
        SettingsGroup::titled("harness-settings-your-own", YOUR_OWN).children(separated(rows))
    }

    /// What Kitling did with the plugins `harness` loads, under its row: "22 plugins in your
    /// Library, 2 stay in Claude Code", and, when any are not in the Library, that line opens
    /// to explain why once per reason with plugins grouped by marketplace. Plugins waiting on
    /// Check automatically offer a button to turn it on in place. Pi, Kiro and Cline instead say
    /// how many plugins they have whose skills Kitling can't see yet ([`Self::render_unread_line`]).
    fn render_plugin_line(&self, harness: HarnessId, cx: &Context<Self>) -> Option<AnyElement> {
        let report = self.plugins.read(cx).report()?;
        let id = harness.wire_value();
        let (_, summary) = report.harnesses.iter().find(|(id, _)| *id == harness)?;
        let line = copy::plugins_line(harness, summary)?;
        let Some((_, groups)) = self
            .plugin_details
            .iter()
            .find(|(details, _)| *details == harness)
        else {
            return Some(Self::note(format!("harness-plugins-{id}"), line, cx).into_any_element());
        };
        let open = self.plugin_details_open.contains(&harness);
        let automatic_checks = self
            .settings_route
            .read(cx)
            .preferences()
            .setup
            .automatic_source_checks;
        let details = v_flex()
            .id(SharedString::from(format!(
                "harness-plugins-details-body-{id}"
            )))
            .pl(px(44.))
            .pb_1()
            .gap_2()
            .children(groups.iter().map(|group| {
                Self::render_plugin_detail_group(harness, group, automatic_checks, cx)
            }));
        Some(
            Collapsible::new()
                .open(open)
                .gap(px(4.))
                .child(
                    // Lined up with the row's text like a note: pulled out by the button's
                    // padding, so its chevron starts where a note's words do.
                    h_flex().pl(px(44.)).child(
                        disclosure_button(
                            SharedString::from(format!("harness-plugins-details-{id}")),
                            line,
                            open,
                            cx,
                        )
                        .ml_neg_2p5()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(at) = view
                                .plugin_details_open
                                .iter()
                                .position(|open| *open == harness)
                            {
                                view.plugin_details_open.remove(at);
                            } else {
                                view.plugin_details_open.push(harness);
                            }
                            cx.notify();
                        })),
                    ),
                )
                .content(details)
                .into_any_element(),
        )
    }

    fn render_plugin_detail_group(
        harness: HarnessId,
        group: &copy::PluginDetailGroup,
        automatic_checks: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = harness.wire_value();
        let (kind, list_label) = match group.reason {
            UnfollowableReason::NoCommit => ("waiting", copy::WAITING_FOR_CHECKS_LIST.to_owned()),
            UnfollowableReason::NoRepository => ("staying", copy::staying_plugins_list(harness)),
        };
        let list = v_flex()
            .id(SharedString::from(format!("harness-plugins-{kind}-{id}")))
            .test_support()
            .role(Role::List)
            .aria_label(list_label)
            .gap_1()
            .children(group.marketplaces.iter().enumerate().map(|(index, text)| {
                div()
                    .id(SharedString::from(format!(
                        "harness-plugins-{kind}-{id}-{index}"
                    )))
                    .test_support()
                    .role(Role::ListItem)
                    .aria_label(text.clone())
                    .min_w_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(text.clone())
            }));
        let explanation = copy::plugin_detail_explanation(group.reason, automatic_checks);
        let action =
            (group.reason == UnfollowableReason::NoCommit && !automatic_checks).then(|| {
                h_flex().pt_1().child(
                    app_button(
                        SharedString::from(format!("harness-plugins-enable-checks-{id}")),
                        ButtonRole::Neutral,
                    )
                    .label(copy::TURN_ON_CHECK_AUTOMATICALLY)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.enable_automatic_checks(cx);
                    })),
                )
            });
        v_flex()
            .gap_1()
            .min_w_0()
            .child(
                div()
                    .id(SharedString::from(format!(
                        "harness-plugins-{kind}-note-{id}"
                    )))
                    .test_support()
                    .role(Role::Note)
                    .aria_label(explanation)
                    .min_w_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(explanation),
            )
            .child(list)
            .children(action)
            .into_any_element()
    }

    /// Under Pi's, Kiro's, or Cline's row while it has plugins whose skills Kitling can't see
    /// yet: "2 packages. Kitling can't see the skills they add yet".
    fn render_unread_line(&self, harness: HarnessId, cx: &Context<Self>) -> Option<AnyElement> {
        let count = self.plugins.read(cx).report()?.unread(harness)?;
        let line = copy::unread_plugins_line(harness, count)?;
        Some(
            Self::note(
                format!("harness-plugins-{}", harness.wire_value()),
                line,
                cx,
            )
            .into_any_element(),
        )
    }

    fn render_root_change(
        change: &engine::harness_catalog::TargetRootChange,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let harness = change.harness;
        let id = harness.wire_value();
        let (title, message) = crate::presenters::root_change_notice(change);
        let supervisor = |cx: &Context<Self>| cx.global::<ApplicationSupervisor>().handle();
        v_flex()
            .id(gpui::SharedString::from(format!(
                "harness-root-change-{id}"
            )))
            .gap_2()
            .child(
                Alert::warning(
                    gpui::SharedString::from(format!("harness-root-change-alert-{id}")),
                    message,
                )
                .title(title),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        app_button(
                            gpui::SharedString::from(format!("harness-root-change-use-{id}")),
                            ButtonRole::Neutral,
                        )
                        .label(USE_NEW_FOLDER)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            supervisor(cx).use_new_harness_folder(harness, cx);
                        })),
                    )
                    .child(
                        app_button(
                            gpui::SharedString::from(format!("harness-root-change-keep-{id}")),
                            ButtonRole::Neutral,
                        )
                        .label(KEEP_PREVIOUS_FOLDER)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            supervisor(cx).keep_previous_harness_folder(harness, cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    fn render_installation_groups(
        &self,
        availability: &HarnessAvailability,
        broken_links: &[(std::path::PathBuf, usize)],
        cx: &Context<Self>,
    ) -> (Option<AnyElement>, Option<AnyElement>) {
        let catalog = &*self.catalog;
        let (on_this_mac, not_installed) = copy::installation_groups(catalog, availability);
        let rows = |harnesses: Vec<HarnessId>| {
            harnesses
                .into_iter()
                .map(|harness| {
                    Self::render_harness_settings_row(
                        harness,
                        self.instruction_file(harness),
                        catalog,
                        availability,
                        broken_links,
                        self.render_unread_line(harness, cx)
                            .or_else(|| self.render_plugin_line(harness, cx)),
                        cx,
                    )
                    .into_any_element()
                })
                .collect::<Vec<_>>()
        };
        let none_found = on_this_mac.is_empty();
        let on_this_mac = (!none_found).then(|| {
            SettingsGroup::titled("harness-settings-list", ON_THIS_MAC)
                .description(Self::group_note(ON_THIS_MAC_DETAIL, cx))
                .children(separated(rows(on_this_mac)))
                .into_any_element()
        });
        // With nothing on this Mac they are the page; otherwise they wait behind a disclosure.
        let count = not_installed.len();
        let open = none_found || self.others_open;
        let not_installed = (count > 0).then(|| {
            let group = SettingsGroup::titled("harness-settings-not-installed", NOT_INSTALLED)
                .when(none_found, |group| {
                    group.description(Self::group_note(NONE_FOUND_NOTE, cx))
                })
                .children(separated(rows(not_installed)));
            if none_found {
                return group.into_any_element();
            }
            v_flex()
                .gap_2()
                .items_start()
                .child(
                    disclosure_button(
                        "harness-others-disclosure",
                        copy::other_supported_label(count),
                        open,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.others_open = !this.others_open;
                        cx.notify();
                    })),
                )
                .when(open, |this| this.child(group))
                .into_any_element()
        });
        (on_this_mac, not_installed)
    }

    fn instruction_file(&self, harness: HarnessId) -> Option<String> {
        self.instruction_files
            .iter()
            .find(|(reader, _)| *reader == harness)
            .map(|(_, file)| file.clone())
    }

    fn read_instruction_files(
        library: &Entity<LibrarySessionController>,
        cx: &App,
    ) -> Vec<(HarnessId, String)> {
        let library = library.read(cx).library_route().read(cx);
        crate::routes::instructions::instructions_route::first_instruction_files(
            library.model().library_status_read_model.as_deref(),
        )
        .into_iter()
        .map(|(harness, entry)| (harness, entry.filename_for(harness).to_owned()))
        .collect()
    }

    fn group_note(text: &'static str, cx: &Context<Self>) -> AnyElement {
        div()
            .id("harness-install-note")
            .test_support()
            .role(Role::Note)
            .aria_label(text)
            .font_weight(gpui::FontWeight::NORMAL)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(text)
            .into_any_element()
    }

    fn render_harness_settings(&self, cx: &Context<Self>) -> gpui::AnyElement {
        if let StatusLoad::Failed { retryable } = self.status {
            let error = if retryable {
                load_failed(
                    "harness-settings-load-error",
                    LOAD_FAILED,
                    "harness-settings-retry",
                    cx.listener(|this, _, window, cx| {
                        this.library
                            .update(cx, |library, cx| library.reload(window, cx));
                    }),
                )
            } else {
                ErrorState::new(
                    "harness-settings-load-error",
                    LOAD_FAILED,
                    LOAD_FAILED_DESCRIPTION,
                )
            };
            return error.into_any_element();
        }
        // Before detection lands nothing reads as found, so every enabled harness would read as
        // missing: the page waits for it.
        let Some(availability) = self
            .harness_availability
            .as_ref()
            .map(|availability| availability.read(cx))
            .filter(|availability| {
                self.status == StatusLoad::Loaded && availability.detection_landed()
            })
        else {
            return loading_panel("harness-settings-loading", "Loading Harness settings", cx)
                .into_any_element();
        };
        let root_changes = availability
            .root_changes()
            .iter()
            .map(|change| Self::render_root_change(change, cx))
            .collect::<Vec<_>>();
        let catalog = &self.catalog;
        let broken_links = self.library.read(cx).broken_link_folders(cx);
        let (on_this_mac, not_installed) =
            self.render_installation_groups(availability, &broken_links, cx);
        let set_up = self
            .settings_route
            .read(cx)
            .preferences()
            .setup
            .harness_configuration_confirmed;
        v_flex()
            .gap_6()
            .when(!set_up, |this| this.child(Self::render_setup_notice()))
            .children(root_changes)
            .children(on_this_mac)
            .children(not_installed)
            .child(self.render_your_own(availability, &broken_links, cx))
            .when(self.undo.read(cx).shows(), |this| {
                this.child(
                    SettingsGroup::titled("settings-section-setup", "Setup")
                        .child(self.undo.clone()),
                )
            })
            .children(
                catalog
                    .rejected
                    .iter()
                    .enumerate()
                    .map(|(index, rejected)| {
                        Alert::error(
                            gpui::SharedString::from(format!("harness-spec-warning-{index}")),
                            crate::presenters::harness_spec_warning(rejected),
                        )
                    }),
            )
            .when_some(
                self.settings_route
                    .read(cx)
                    .preferences()
                    .setup_error
                    .clone(),
                |this, error| {
                    this.child(crate::routes::settings::settings_view::settings_error(
                        "harness-settings-save-error",
                        error,
                    ))
                },
            )
            .into_any_element()
    }
}

fn separated(rows: Vec<AnyElement>) -> impl Iterator<Item = AnyElement> {
    rows.into_iter().enumerate().flat_map(|(index, row)| {
        (index > 0)
            .then(|| Separator::horizontal().into_any_element())
            .into_iter()
            .chain([row])
    })
}

impl gpui::Render for HarnessesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_harness_settings(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::desktop_shell::KitlingDesktop;
    use crate::test_harness::{mount, settle};
    use desktop_app::navigation::Route;
    use desktop_ui::rendered_node;
    use gpui::{StyleRefinement, TestAppContext};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct Page {
        harnesses: Entity<HarnessesView>,
    }

    impl Page {
        fn new(shell: &Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
            let route = shell.read(cx).library_route.clone();
            crate::routes::library::library_route::LibraryRoute::mutate(&route, cx, |route| {
                route.accept_status(engine::read_models::LibraryStatusReadModel::empty(
                    engine::ids::LibraryId::from_u128(1),
                ));
            });
            Self::before_status(shell, cx)
        }

        fn before_status(shell: &Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
            let (library, settings_route) = {
                let shell = shell.read(cx);
                (shell.library.clone(), shell.settings_route.clone())
            };
            let plugins = shell
                .read(cx)
                .library
                .read(cx)
                .install()
                .read(cx)
                .harness_plugins()
                .clone();
            let catalog = std::sync::Arc::new(runtime::harness_catalog::current());
            let harnesses =
                cx.new(|cx| HarnessesView::new(&library, settings_route, plugins, catalog, cx));
            Self { harnesses }
        }
    }

    impl gpui::Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                self.harnesses
                    .clone()
                    .cached(StyleRefinement::default().size_full()),
            )
        }
    }

    #[gpui::test]
    fn a_status_that_fails_to_load_offers_a_retry(cx: &mut TestAppContext) {
        cx.update(ApplicationSupervisor::install_for_test);
        cx.run_until_parked();
        let (shell, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| {
            Page::before_status(&shell, cx)
        });
        settle(cx);
        shell.update(cx, |shell, cx| {
            shell.library.update(cx, |library, cx| {
                library.set_status(
                    desktop_app::library_session::LibraryWatchStatus::Error(
                        desktop_app::library_session::LibraryWatchStatusError::RefreshFailed,
                    ),
                    cx,
                );
            });
        });
        settle(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(
                !gpui_base::test_support::snapshots(window)
                    .iter()
                    .any(|node| {
                        node.path().last()
                            == Some(&gpui::ElementId::from("harness-settings-loading"))
                    }),
                "no endless spinner"
            );
            let error = rendered_node(window, "harness-settings-load-error");
            assert_eq!(error.role(), Some(Role::Alert));
            assert_eq!(
                error.label(),
                Some("Couldn’t check your harnesses. Nothing in your Library changed.")
            );
            let retry = rendered_node(window, "harness-settings-retry");
            assert_eq!(retry.role(), Some(Role::Button));
            assert_eq!(retry.label(), Some(crate::presenters::TRY_AGAIN));
        });
    }

    #[gpui::test]
    fn harness_rows_follow_each_detection_pass(cx: &mut TestAppContext) {
        let detected = Arc::new(AtomicBool::new(false));
        let handle = cx.update(|app| {
            ApplicationSupervisor::install_for_test(app);
            app.global::<ApplicationSupervisor>().handle()
        });
        cx.run_until_parked();
        let probe = Arc::clone(&detected);
        handle.set_harness_detector_for_test(move |host| {
            let found = probe.load(Ordering::SeqCst);
            HarnessConfigurationReadModel {
                confirmed: host.is_confirmed(),
                harnesses: vec![DeviceHarnessState {
                    harness: HarnessId::Codex,
                    detected: found,
                    enabled: found,
                    active: found,
                    folder: None,
                    folder_from_env: None,
                }],
            }
        });
        let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
        let switch = "enable-harness-Codex";

        assert!(cx.update(|_, app| handle.configure_harnesses(app, false, [])));
        settle(cx);
        cx.update(|window, _| {
            assert!(
                gpui_base::test_support::find(window, &[], &switch.into()).is_none(),
                "a harness that is not installed has no switch"
            );
            let note = rendered_node(window, "harness-install-note");
            assert_eq!(note.label(), Some(NONE_FOUND_NOTE));
            let link = rendered_node(window, "settings-install-codex");
            assert_eq!(
                link.label(),
                Some("Get Codex, opens in your browser"),
                "it offers its maker's install page instead"
            );
        });

        // A detection pass finds Codex; the page shows it without anything else notifying.
        detected.store(true, Ordering::SeqCst);
        assert!(cx.update(|_, app| handle.configure_harnesses(app, true, [HarnessId::Codex])));
        settle(cx);
        cx.update(|window, _| {
            let node = rendered_node(window, switch);
            assert_eq!(node.checked(), Some(true), "{node:?}");
            assert!(
                gpui_base::test_support::find(window, &[], &"settings-install-codex".into())
                    .is_none(),
                "a harness on this Mac is not offered for install"
            );
        });
    }

    #[gpui::test]
    fn a_turned_off_reader_of_codexs_folder_says_it_still_gets_skills(cx: &mut TestAppContext) {
        let handle = cx.update(|app| {
            ApplicationSupervisor::install_for_test(app);
            app.global::<ApplicationSupervisor>().handle()
        });
        cx.run_until_parked();
        let read_model = HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: [
                (HarnessId::Codex, true),
                (HarnessId::Cursor, false),
                (HarnessId::DeepSeek, true),
            ]
            .map(|(harness, enabled)| DeviceHarnessState {
                harness,
                detected: true,
                enabled,
                active: enabled,
                folder: None,
                folder_from_env: None,
            })
            .to_vec(),
        };
        let detected = read_model.clone();
        handle.set_harness_detector_for_test(move |_| detected.clone());
        let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
        assert!(cx.update(|_, app| handle.configure_harnesses(
            app,
            true,
            [HarnessId::Codex, HarnessId::DeepSeek]
        )));
        settle(cx);
        let expected = crate::presenters::still_gets_skills_line(
            HarnessId::Cursor,
            &runtime::harness_catalog::current(),
            &read_model,
        );
        assert!(expected.is_some());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let line = |harness: &str| {
                gpui_base::test_support::find(
                    window,
                    &[],
                    &format!("harness-still-gets-skills-{harness}").into(),
                )
                .and_then(|node| node.label().map(ToOwned::to_owned))
            };
            assert_eq!(line("cursor"), expected);
            assert_eq!(line("codex"), None);
            assert_eq!(line("deepseek"), None);
        });
    }

    fn present(window: &Window, id: &str) -> bool {
        gpui_base::test_support::find(window, &[], &SharedString::from(id.to_owned()).into())
            .is_some()
    }

    fn click(id: &str, cx: &mut gpui::VisualTestContext) {
        let bounds = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            rendered_node(window, SharedString::from(id.to_owned())).bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        settle(cx);
    }

    /// The app showing Settings › Harnesses with Claude Code found on this Mac, enabled as the
    /// supervisor's configuration says; the saved Setup choice is `confirmed`.
    fn claude_code_found(
        cx: &mut TestAppContext,
        confirmed: bool,
    ) -> (Entity<KitlingDesktop>, &mut gpui::VisualTestContext) {
        let handle = cx.update(|app| {
            ApplicationSupervisor::install_for_test(app);
            app.global::<ApplicationSupervisor>().handle()
        });
        cx.run_until_parked();
        handle.set_harness_detector_for_test(|host| {
            let enabled = host
                .configuration()
                .snapshot()
                .is_enabled_for_detection(HarnessId::ClaudeCode, true);
            HarnessConfigurationReadModel {
                confirmed: host.is_confirmed(),
                harnesses: vec![DeviceHarnessState {
                    harness: HarnessId::ClaudeCode,
                    detected: true,
                    enabled,
                    active: enabled,
                    folder: None,
                    folder_from_env: None,
                }],
            }
        });
        let (shell, cx) = crate::test_harness::root_shell_window(cx);
        shell.update_in(cx, |shell, window, cx| {
            crate::routes::library::library_route::LibraryRoute::mutate(
                &shell.library_route,
                cx,
                |route| {
                    route.accept_status(engine::read_models::LibraryStatusReadModel::empty(
                        engine::ids::LibraryId::from_u128(1),
                    ));
                },
            );
            shell.show_settings(&crate::actions::ShowSettings, window, cx);
            shell.set_settings_page(
                crate::shell::navigation::SettingsPage::Harnesses,
                window,
                cx,
            );
        });
        if confirmed {
            cx.update(|_, cx| {
                drop(desktop_app::preference_writer::change_setup(
                    desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
                        confirmed: true,
                        enabled_mask: 0,
                        offered_mask: 0,
                    },
                    cx,
                ));
            });
        }
        // The supervisor starts confirmed with nothing chosen; a detection pass lands either way.
        cx.update(|_, app| {
            if !handle.configure_harnesses(app, confirmed, []) {
                handle.detect_harnesses_for_test(app);
            }
        });
        settle(cx);
        (shell, cx)
    }

    #[gpui::test]
    fn until_setup_is_confirmed_the_page_offers_to_finish_it(cx: &mut TestAppContext) {
        let (shell, cx) = claude_code_found(cx, false);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let notice = rendered_node(window, "harness-setup-notice");
            assert_eq!(notice.role(), Some(Role::Status));
            assert_eq!(notice.label(), Some(copy::NO_HARNESSES_CHOSEN));
            assert_eq!(
                rendered_node(window, "harness-finish-setup").label(),
                Some(copy::FINISH_SETUP)
            );
            assert!(
                !present(window, "open-harness-instructions-claude-code"),
                "an off harness has no instructions link"
            );
        });
        click("harness-finish-setup", cx);
        assert_eq!(shell.read_with(cx, KitlingDesktop::route), Route::Setup);
    }

    #[gpui::test]
    fn once_setup_is_confirmed_the_page_does_not_offer_it(cx: &mut TestAppContext) {
        let (_, cx) = claude_code_found(cx, true);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(!present(window, "harness-setup-notice"));
            assert!(!present(window, "harness-finish-setup"));
        });
    }

    /// The saved lifecycle and the Setup session after turning Claude Code on from a skipped
    /// Setup, with the harness choice saved `confirmed` before.
    fn turn_claude_code_on_after_a_skip(
        cx: &mut TestAppContext,
        confirmed: bool,
    ) -> (bool, bool, desktop_app::setup::SetupState) {
        let (shell, cx) = claude_code_found(cx, confirmed);
        shell.update(cx, |shell, cx| {
            shell.setup_route.update(cx, |route, cx| {
                route.update_session(
                    |session| {
                        // A confirmed choice no longer waits; an unconfirmed first run still does.
                        if confirmed {
                            session.confirm_choices();
                        }
                        session.skip();
                    },
                    cx,
                );
            });
        });
        click("enable-harness-ClaudeCode", cx);
        let saved = cx.update(|_, cx| desktop_app::preference_writer::load_setup(cx).0);
        assert!(saved.harness_configuration_confirmed);
        assert_eq!(
            engine::harness_catalog::harnesses_from_mask(saved.enabled_harnesses_mask),
            [HarnessId::ClaudeCode]
        );
        let (awaiting, state) = shell.read_with(cx, |shell, cx| {
            let session = shell.setup_route.read(cx).session();
            (session.awaiting_choices(), session.state())
        });
        (saved.is_completed(), awaiting, state)
    }

    #[gpui::test]
    fn turning_a_harness_on_before_setup_finishes_it(cx: &mut TestAppContext) {
        let (completed, awaiting, state) = turn_claude_code_on_after_a_skip(cx, false);
        assert!(completed);
        assert!(!awaiting);
        assert_ne!(state, desktop_app::setup::SetupState::Skipped);
    }

    #[gpui::test]
    fn turning_a_harness_on_after_setup_leaves_setup_alone(cx: &mut TestAppContext) {
        let (completed, awaiting, state) = turn_claude_code_on_after_a_skip(cx, true);
        assert!(!completed);
        assert!(!awaiting);
        assert_eq!(state, desktop_app::setup::SetupState::Skipped);
    }

    /// Every harness on this Mac, full or skills-only, is under On this Mac with the same
    /// switch: a skills-only one found but never turned on is off until the person turns it on.
    /// Every one not installed waits behind Other supported harnesses, with its maker's page.
    #[gpui::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one page, before and after the disclosure"
    )]
    fn every_installed_harness_has_a_switch_and_the_rest_are_not_installed(
        cx: &mut TestAppContext,
    ) {
        let handle = cx.update(|app| {
            ApplicationSupervisor::install_for_test(app);
            app.global::<ApplicationSupervisor>().handle()
        });
        cx.run_until_parked();
        handle.set_harness_detector_for_test(move |_| HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: [
                (HarnessId::Codex, true, true, Some("~/.codex")),
                (HarnessId::Gemini, true, false, None),
                (HarnessId::Kiro, true, true, Some("~/.kiro")),
            ]
            .map(|(harness, detected, enabled, folder)| DeviceHarnessState {
                harness,
                detected,
                enabled,
                active: enabled,
                folder: folder.map(ToOwned::to_owned),
                folder_from_env: None,
            })
            .to_vec(),
        });
        let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
        assert!(cx.update(|_, app| handle.configure_harnesses(
            app,
            true,
            [HarnessId::Codex, HarnessId::Kiro]
        )));
        settle(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let gemini = rendered_node(window, "enable-harness-Gemini");
            assert_eq!(
                gemini.checked(),
                Some(false),
                "found, but never on by itself"
            );
            assert!(
                !present(window, "turn-on-harness-gemini"),
                "no Turn on button"
            );
            assert_eq!(
                rendered_node(window, "enable-harness-Kiro").checked(),
                Some(true)
            );
            let description = |harness: &str| {
                rendered_node(
                    window,
                    SharedString::from(format!("harness-settings-row-{harness}")),
                )
            };
            assert_eq!(
                description("codex").description(),
                Some("~/.codex (default)")
            );
            assert_eq!(
                description("gemini").description(),
                Some("Found on this Mac, skills only"),
                "off, it says only that it was found"
            );
            assert_eq!(
                description("kiro").description(),
                Some("~/.kiro (default), skills only")
            );
            assert!(present(window, "open-harness-instructions-codex"));
            assert!(
                !present(window, "open-harness-instructions-gemini"),
                "skills-only harnesses have no instructions"
            );
            assert!(
                !present(window, "harness-settings-row-cursor"),
                "the ones not installed wait behind the disclosure"
            );
            assert_eq!(
                rendered_node(window, "harness-others-disclosure").label(),
                Some("Other supported harnesses (10)")
            );
            assert_eq!(
                rendered_node(window, "harness-install-note").label(),
                Some(copy::ON_THIS_MAC_DETAIL)
            );
            assert_eq!(
                rendered_node(window, "harness-add").label(),
                Some(crate::routes::settings::harness_presenters::ADD_HARNESS)
            );
        });
        let disclosure = cx.update(|window, _| {
            rendered_node(window, "harness-others-disclosure")
                .bounds()
                .center()
        });
        cx.simulate_click(disclosure, gpui::Modifiers::none());
        settle(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let description = |harness: &str| {
                rendered_node(
                    window,
                    SharedString::from(format!("harness-settings-row-{harness}")),
                )
            };
            assert_eq!(
                description("copilot").description(),
                Some(crate::routes::settings::harness_presenters::SKILLS_ONLY),
                "not installed, but says what it gets"
            );
            assert_eq!(description("cursor").description(), None, "not installed");
            for harness in ["claude-code", "cursor", "copilot", "cline", "amp"] {
                assert!(
                    present(window, &format!("settings-install-{harness}")),
                    "{harness} offers its maker's page"
                );
            }
            assert!(!present(window, "settings-install-gemini"));
        });
    }

    #[gpui::test]
    fn a_missing_harness_that_is_still_on_offers_turn_off(cx: &mut TestAppContext) {
        let handle = cx.update(|app| {
            ApplicationSupervisor::install_for_test(app);
            app.global::<ApplicationSupervisor>().handle()
        });
        cx.run_until_parked();
        handle.set_harness_detector_for_test(move |_| HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: [
                (HarnessId::Codex, true, true),
                (HarnessId::Gemini, false, true),
            ]
            .map(|(harness, detected, enabled)| DeviceHarnessState {
                harness,
                detected,
                enabled,
                active: detected && enabled,
                folder: None,
                folder_from_env: None,
            })
            .to_vec(),
        });
        let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
        assert!(cx.update(|_, app| handle.configure_harnesses(
            app,
            true,
            [HarnessId::Codex, HarnessId::Gemini]
        )));
        settle(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                rendered_node(window, "harness-missing-gemini").label(),
                Some("Not found on this Mac, still enabled. Skills only")
            );
            assert_eq!(
                rendered_node(window, "turn-off-harness-gemini").label(),
                Some("Turn off Gemini CLI")
            );
            assert!(!present(window, "enable-harness-Gemini"), "no switch");
            let codex = rendered_node(window, "harness-settings-row-codex").bounds();
            let gemini = rendered_node(window, "harness-settings-row-gemini").bounds();
            assert!(gemini.top() > codex.top(), "the missing one is last");
        });
    }

    #[gpui::test]
    fn a_harness_the_person_added_waits_for_a_restart(cx: &mut TestAppContext) {
        let home = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let specs = home.path().join("harnesses");
        let draft = custom_harness::HarnessDraft {
            name: "Hermes".to_owned(),
            skills_folder: "~/.hermes/skills".to_owned(),
            project_folder: String::new(),
        };
        custom_harness::save(&specs, home.path(), &draft, None, &[])
            .unwrap_or_else(|error| panic!("{error}"));
        cx.update(|app| {
            desktop_app::host::Host {
                harness_specs: Some(specs.clone()),
                ..desktop_app::host::Host::inert()
            }
            .install(app);
            ApplicationSupervisor::install_for_test(app);
        });
        cx.run_until_parked();
        let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
        settle(cx);
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, "harness-more-custom:hermes").label(),
                Some("More actions for Hermes")
            );
            assert_eq!(
                rendered_node(window, "harness-restart-custom:hermes").label(),
                Some(crate::routes::settings::harness_presenters::RESTART_NOW)
            );
        });
    }

    fn mixed_codex_plugins_read() -> Arc<desktop_app::library_queries::HarnessPluginsRead> {
        use engine::plugin_provision::{
            HarnessPluginSummary, HarnessPluginsReport, UnfollowablePlugin,
        };
        let item = |plugin: &str, marketplace: &str, reason| UnfollowablePlugin {
            plugin: plugin.to_owned(),
            marketplace: marketplace.to_owned(),
            reason,
        };
        Arc::new(desktop_app::library_queries::HarnessPluginsRead {
            report: HarnessPluginsReport {
                harnesses: vec![(
                    HarnessId::Codex,
                    HarnessPluginSummary {
                        in_library: 1,
                        unfollowable: vec![
                            item("pg", "aiguide", UnfollowableReason::NoCommit),
                            item("sql", "aiguide", UnfollowableReason::NoCommit),
                            item("scratchpad", "my-tools", UnfollowableReason::NoRepository),
                        ],
                    },
                )],
                ..Default::default()
            },
            sources: Vec::new(),
        })
    }

    #[gpui::test]
    fn plugin_details_group_by_reason_and_turn_on_automatic_checks(cx: &mut TestAppContext) {
        let handle = cx.update(|app| {
            ApplicationSupervisor::install_for_test(app);
            app.global::<ApplicationSupervisor>().handle()
        });
        cx.run_until_parked();
        handle.set_harness_detector_for_test(move |_| HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: vec![DeviceHarnessState {
                harness: HarnessId::Codex,
                detected: true,
                enabled: true,
                active: true,
                folder: Some("~/.codex".to_owned()),
                folder_from_env: None,
            }],
        });
        let (shell, view, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
        assert!(cx.update(|_, app| handle.configure_harnesses(app, true, [HarnessId::Codex])));
        shell.update(cx, |shell, cx| {
            drop(shell.settings_route.update(cx, |settings, cx| {
                settings.change_setup(
                    desktop_app::preference_writer::SetupPreferenceChange::AutomaticSourceChecks(
                        false,
                    ),
                    cx,
                )
            }));
            shell
                .library
                .read(cx)
                .install()
                .read(cx)
                .harness_plugins()
                .clone()
                .update(cx, |plugins, cx| {
                    plugins.receive(mixed_codex_plugins_read(), cx);
                });
        });
        settle(cx);

        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let disclosure = rendered_node(window, "harness-plugins-details-codex");
            assert_eq!(
                disclosure.label(),
                Some("1 plugin in your Library, 2 waiting for automatic checks, 1 stays in Codex")
            );
            assert!(!present(window, "harness-plugins-waiting-codex-0"));
        });

        view.update(cx, |page, cx| {
            page.harnesses.update(cx, |harnesses, cx| {
                harnesses.plugin_details_open.push(HarnessId::Codex);
                cx.notify();
            });
        });
        settle(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                rendered_node(window, "harness-plugins-waiting-note-codex").label(),
                Some(copy::WAITING_FOR_CHECKS_NOTE)
            );
            assert_eq!(
                rendered_node(window, "harness-plugins-waiting-codex-0").label(),
                Some("aiguide: pg, sql")
            );
            assert_eq!(
                rendered_node(window, "harness-plugins-staying-note-codex").label(),
                Some(copy::LOCAL_MARKETPLACE_NOTE)
            );
            assert_eq!(
                rendered_node(window, "harness-plugins-staying-codex-0").label(),
                Some("my-tools: scratchpad")
            );
            assert_eq!(
                rendered_node(window, "harness-plugins-enable-checks-codex").label(),
                Some(copy::TURN_ON_CHECK_AUTOMATICALLY)
            );
        });

        view.update(cx, |page, cx| {
            page.harnesses.update(cx, |harnesses, cx| {
                harnesses.enable_automatic_checks(cx);
            });
        });
        settle(cx);
        assert!(shell.read_with(cx, |shell, cx| {
            shell
                .settings_route
                .read(cx)
                .preferences()
                .setup
                .automatic_source_checks
        }));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(!present(window, "harness-plugins-enable-checks-codex"));
            assert_eq!(
                rendered_node(window, "harness-plugins-waiting-note-codex").label(),
                Some(copy::WAITING_FOR_NEXT_CHECK_NOTE)
            );
        });
    }
}
