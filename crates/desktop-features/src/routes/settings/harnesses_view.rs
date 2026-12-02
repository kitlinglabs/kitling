//! Harness configuration presented as a Settings page: every built-in harness on this Mac (full
//! and skills-only alike, each with the same switch), those not installed, and the harnesses the
//! person added (docs/library-control-plan.md, Phase 6; wireframes L7 and L8).

use super::settings_view::SettingsGroup;
use crate::features::harness_icons::icon as harness_icon;
use crate::features::harness_install::install_link;
use crate::routes::library::harness_plugins::{
    HarnessPlugins, MOVE_INTO_KITLING, move_detail, move_line,
};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::library::sources_state::SourcesState;
use crate::routes::paged_query_collection::{LOAD_FAILED_DESCRIPTION, TRY_AGAIN};
use crate::routes::settings::add_harness_sheet::{AddHarnessEvent, AddHarnessSheet, SHEET_WIDTH};
use crate::routes::settings::harness_presenters::{
    self as copy, ADD_A_HARNESS, ADD_A_HARNESS_DETAIL, ADD_HARNESS, CANCEL, EDIT, NOT_INSTALLED,
    ON_THIS_MAC, ON_THIS_MAC_DETAIL, REMOVE, REMOVE_DETAIL, REMOVED_WAITS, RESTART_NOW, STILL_ON,
    YOUR_OWN,
};
use crate::routes::settings::settings_route::SettingsRoute;
use crate::routes::settings::settings_view::{
    settings_action_button, settings_group, settings_row_with_leading,
};
use desktop_app::library_session::LibraryWatchStatus;
use desktop_app::library_status::library_watch_needs_retry;
use desktop_app::supervisor::{ApplicationSupervisor, HarnessAvailability};
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button};
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::feedback::loading_panel;
use domain::harness::HarnessId;
use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FocusHandle, Role, SharedString, Subscription, Task,
    Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
    alert::Alert,
    button::ButtonVariants as _,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
    separator::Separator,
    switch::Switch,
    v_flex,
};
use runtime::custom_harness::{self, CustomHarness};

/// A harness the person added while its folder is not found on this Mac.
const NOT_FOUND: &str = "Not found";

/// Said once above the list while no AI harness is on this Mac, instead of on every row.
/// Detection looks for each harness's own folder, which it makes when first opened.
pub(crate) const NONE_FOUND_NOTE: &str =
    "No AI harness on this Mac yet. Install one and open it once.";

/// The error state in place of the harness list when the Library's status, which detects the
/// harnesses, failed to load. Only the list failed: the plugin name and harness checks below it
/// still work.
const LOAD_FAILED: &str = "Couldn’t check your harnesses";

/// The choice on a harness folder that changed since the last launch: deliver to the folder it
/// resolves now.
const USE_NEW_FOLDER: &str = "Use new folder";

/// The other choice: Kitling leaves the new folder alone this session.
const KEEP_PREVIOUS_FOLDER: &str = "Keep previous";

/// Where the Library's status, which the page lists harnesses from, stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StatusLoad {
    Loading,
    Loaded,
    /// The read failed before the status ever loaded; `retryable` unless the Library is
    /// unusable, when trying again can only fail the same way.
    Failed {
        retryable: bool,
    },
}

/// Where a harness the person wrote a spec for by hand stands, as its row's description: its
/// spec file, not a switch, turns it on.
const fn spec_status(detected: bool, enabled: bool) -> &'static str {
    match (detected, enabled) {
        (true, _) => "Enabled by its spec file",
        (false, true) => "Not detected on this Mac",
        (false, false) => NOT_FOUND,
    }
}

/// Opening a harness's instructions goes through the Resource editor, which the Settings view
/// holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HarnessesEvent {
    OpenInstructions(HarnessId),
    /// Open the picker that brings a harness's plugins to the others.
    AddPlugins,
}

/// The Harnesses settings page. It observes the Library session (for whether its status loaded),
/// Settings preferences (for harness enablement), the supervisor's Harness availability (for
/// what is detected and enabled), and the last harness check's skipped items, and changes
/// enablement itself.
pub(crate) struct HarnessesView {
    settings_route: Entity<SettingsRoute>,
    /// The Library session, which Try again reloads.
    library: Entity<LibrarySessionController>,
    /// The supervisor's published Harness read model; absent only without a supervisor.
    harness_availability: Option<Entity<HarnessAvailability>>,
    /// Whether the Library status has loaded; the page shows a loading panel until it has, or
    /// the failure when it could not.
    status: StatusLoad,
    /// What the last harness check skipped, as display text.
    /// The plugins a harness has that the user's other harnesses could.
    plugins: Entity<HarnessPlugins>,
    sources: Entity<SourcesState>,
    /// Every known Harness and the skipped spec files, read once by the shell and shared with
    /// Setup rather than read on every render.
    catalog: std::sync::Arc<engine::harness_catalog::HarnessCatalog>,
    /// The harnesses the person added in Kitling (`harnesses/<slug>.toml`), read off the
    /// foreground.
    custom: Vec<CustomHarness>,
    custom_load: Option<Task<()>>,
    /// The person's harnesses changed, and those removed, in this session: the registry reads
    /// spec files at launch, so each change waits for a restart.
    changed: Vec<HarnessId>,
    removed: Vec<HarnessId>,
    /// The open Add a harness sheet, and the dialog that holds it.
    sheet: Option<(Entity<AddHarnessSheet>, Subscription)>,
    sheet_dialog: Option<FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HarnessesEvent> for HarnessesView {}

impl HarnessesView {
    pub(crate) fn new(
        library: &Entity<LibrarySessionController>,
        settings_route: Entity<SettingsRoute>,
        plugins: Entity<HarnessPlugins>,
        sources: Entity<SourcesState>,
        catalog: std::sync::Arc<engine::harness_catalog::HarnessCatalog>,
        cx: &mut Context<Self>,
    ) -> Self {
        let library_route = library.read(cx).library_route().clone();
        let harness_availability = cx
            .try_global::<ApplicationSupervisor>()
            .map(|supervisor| supervisor.harness_availability().clone());
        let mut subscriptions = vec![
            // The Library route and session notify on every query, page, and sync change; the
            // page renders only whether its status has loaded.
            cx.observe(&library_route, |this, _, cx| this.observe_status(cx)),
            cx.observe(library, |this, _, cx| this.observe_status(cx)),
            cx.observe(&settings_route, |_, _, cx| cx.notify()),
        ];
        if let Some(availability) = &harness_availability {
            subscriptions.push(cx.observe(availability, |_, _, cx| cx.notify()));
        }
        subscriptions.push(cx.observe(&plugins, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&sources, |_, _, cx| cx.notify()));
        let mut view = Self {
            status: Self::status_load(library, cx),
            library: library.clone(),
            harness_availability,
            settings_route,
            plugins,
            sources,
            catalog,
            custom: Vec::new(),
            custom_load: None,
            changed: Vec::new(),
            removed: Vec::new(),
            sheet: None,
            sheet_dialog: None,
            _subscriptions: subscriptions,
        };
        view.load_custom(cx);
        view
    }

    /// Reads the harnesses the person added from the folder Add a harness saves to.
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

    /// Opens the Add a harness sheet, or (`editing`) the same sheet on a harness the person
    /// added.
    fn open_sheet(
        &mut self,
        editing: Option<CustomHarness>,
        window: &mut Window,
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
        let sheet = cx.new(|cx| AddHarnessSheet::new(editing, others, home, directory, window, cx));
        let title = SharedString::from(sheet.read(cx).title());
        let subscription =
            cx.subscribe_in(&sheet, window, |view, _, event, window, cx| match event {
                AddHarnessEvent::Saved { harness, added } => {
                    view.sheet_saved(harness.clone(), *added, window, cx);
                }
            });
        let view = cx.weak_entity();
        let body = sheet.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let view = view.clone();
            dialog
                .title(title.clone())
                .w(px(SHEET_WIDTH))
                .px(px(28.))
                .py(px(28.))
                .close_button(false)
                .overlay_closable(false)
                .child(body.clone())
                .footer(AddHarnessSheet::footer(&body, cx))
                // Return in a field never saves: Add harness takes a click.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, _, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.sheet = None;
                        view.sheet_dialog = None;
                        cx.notify();
                    });
                    true
                })
        });
        self.sheet_dialog = window.focused(cx);
        self.sheet = Some((sheet, subscription));
        cx.notify();
    }

    /// The sheet saved a harness: it closes, and the row shows it waiting for a restart.
    fn sheet_saved(
        &mut self,
        harness: CustomHarness,
        added: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.sheet_dialog.take() {
            window.close_dialog_by_focus(&dialog, cx);
        }
        self.sheet = None;
        if !added && !self.changed.contains(&harness.harness) {
            self.changed.push(harness.harness);
        }
        window.push_notification(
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

    /// Remove, once confirmed: deletes the spec file. The registry keeps the harness until
    /// Kitling restarts, and what Kitling sent to its folder stays there.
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
        if self.status != status {
            self.status = status;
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
        match library.session().status() {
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

    fn apply_harness_configuration(
        &self,
        enabled_harnesses: &[HarnessId],
        notification: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let change = desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
            confirmed: true,
            enabled_mask: engine::harness_catalog::harnesses_to_mask(
                enabled_harnesses.iter().copied(),
            ),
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
        let (detected, mut enabled_harnesses) = {
            let read_model = cx
                .global::<ApplicationSupervisor>()
                .harness_availability()
                .read(cx)
                .read_model();
            (
                Self::harness_observation(harness, read_model)
                    .is_some_and(|observation| observation.detected),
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
            if enabled {
                format!("{harness_name} enabled. Library Resources will stay available there.")
            } else {
                format!("{harness_name} disabled. Existing files were left in place.")
            },
            window,
            cx,
        );
    }

    /// Opens the harness's instructions page.
    fn harness_instructions_button(harness: HarnessId, cx: &Context<Self>) -> impl IntoElement {
        let harness_name = runtime::harness_catalog::display_name(harness);
        settings_action_button(
            gpui::SharedString::from(format!(
                "open-harness-instructions-{}",
                harness.wire_value()
            )),
            "Instructions",
        )
        .accessibility_label(format!("Instructions for {harness_name}"))
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.emit(HarnessesEvent::OpenInstructions(harness));
        }))
    }

    /// Turns the harness on or off; a harness not on this Mac can only be turned off.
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

    /// One row per harness: its mark, name, and where it stands as the description, then the
    /// instructions page (full harnesses only) and the enable switch, which every harness on
    /// this Mac has. The switch carries no state label beside it. On this Mac the description is
    /// the folder Kitling syncs to while the harness is on, or Off, with Skills only for one
    /// that gets only Skills. A harness not on this Mac offers its maker's install page instead,
    /// under a heading that says so, so its row carries no status unless it is still on.
    fn render_harness_settings_row(
        harness: HarnessId,
        catalog: &engine::harness_catalog::HarnessCatalog,
        read_model: &HarnessConfigurationReadModel,
        broken_links: &[(std::path::PathBuf, usize)],
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let observation = Self::harness_observation(harness, read_model);
        let detected = observation.is_some_and(|observation| observation.detected);
        let enabled = observation.is_some_and(|observation| observation.enabled);
        let harness_name = runtime::harness_catalog::display_name(harness);
        // A custom Harness is enabled by its spec file, so it has no switch of its own.
        let spec_controlled = !harness.is_built_in();
        let skills_only = harness.is_skills_only();
        let folder = crate::presenters::harness_folder_line(harness, read_model);
        let status = if spec_controlled {
            Some(spec_status(detected, enabled).to_owned())
        } else if detected {
            Some(copy::installed_status(
                enabled,
                folder.as_deref(),
                skills_only,
            ))
        } else {
            enabled.then(|| STILL_ON.to_owned())
        };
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
        let row = settings_row_with_leading(
            gpui::SharedString::from(format!("harness-settings-row-{}", harness.wire_value())),
            harness_name,
            status.map(Into::into),
            Self::mark(harness, cx),
            // A harness not on this Mac has nothing to switch on and no instructions file yet:
            // its row offers only the way to get it. A skills-only one has no instructions.
            h_flex()
                .items_center()
                .gap_3()
                .when(has_controls && !skills_only, |this| {
                    this.child(Self::harness_instructions_button(harness, cx))
                })
                .when(has_controls, |this| this.child(switch))
                .children(install_url.map(|url| install_link("settings", harness, url))),
            cx,
        )
        .test_support();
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
                                gpui_component::button::Button::new(gpui::SharedString::from(
                                    format!(
                                        "harness-broken-links-show-{}-{index}",
                                        harness.wire_value()
                                    ),
                                ))
                                .link()
                                .xsmall()
                                .label("Show in Finder")
                                .accessibility_label(format!("Show in Finder: {line}"))
                                .on_click(move |_, _, cx| cx.reveal_path(&folder)),
                            )
                    }),
            )
    }

    /// A harness's mark on its tile, leading its row.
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

    /// A muted line under a harness's name, lined up with the row's text (past the 32 px mark
    /// and its 12 px gap): where Kitling delivers for it, or that it gets skills through
    /// another harness's folder.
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

    /// A titled group of harness rows: the title is a level 2 heading, with `note` under it.
    fn group(id: &'static str, title: &'static str, note: Option<AnyElement>) -> SettingsGroup {
        settings_group(id).accessibility_label(title).title(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .id("title")
                        .test_support()
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(title)
                        .child(title),
                )
                .children(note),
        )
    }

    /// A harness the person added in Kitling: where it reads skills, Restart now while a change
    /// waits for one, and ⋯ with Edit and Remove.
    fn render_custom_row(&self, harness: &CustomHarness, cx: &Context<Self>) -> AnyElement {
        let id = harness.harness.wire_value();
        let waits = !self.catalog.ids().any(|loaded| loaded == harness.harness)
            || self.changed.contains(&harness.harness)
            || self.removed.contains(&harness.harness);
        let name = harness.draft.name.clone();
        let edit = harness.clone();
        let remove = harness.clone();
        let view = cx.weak_entity();
        let more = icon_button(
            SharedString::from(format!("harness-more-{id}")),
            copy::more_actions_label(&name),
            Icon::new(IconName::Ellipsis),
            cx,
        )
        .dropdown_menu(move |popup, _: &mut Window, _| {
            let (edit, remove) = (edit.clone(), remove.clone());
            let (edit_view, remove_view) = (view.clone(), view.clone());
            popup
                .min_w(px(160.))
                .item(PopupMenuItem::new(EDIT).on_click(move |_, window, cx| {
                    let _ = edit_view.update(cx, |view, cx| {
                        view.open_sheet(Some(edit.clone()), window, cx);
                    });
                }))
                .item(PopupMenuItem::new(REMOVE).on_click(move |_, window, cx| {
                    let _ = remove_view.update(cx, |_, cx| {
                        Self::remove_custom(remove.clone(), window, cx);
                    });
                }))
        });
        settings_row_with_leading(
            SharedString::from(format!("harness-settings-row-{id}")),
            name,
            Some(copy::your_own_description(&harness.draft.skills_folder, waits).into()),
            Self::mark(harness.harness, cx),
            h_flex()
                .items_center()
                .gap_2()
                .when(waits, |this| this.child(Self::restart_button(id, cx)))
                .child(more),
            cx,
        )
        .into_any_element()
    }

    /// A harness the person removed in this session, still read until Kitling restarts.
    fn render_removed_row(harness: HarnessId, cx: &Context<Self>) -> AnyElement {
        let id = harness.wire_value();
        settings_row_with_leading(
            SharedString::from(format!("harness-settings-row-{id}")),
            runtime::harness_catalog::display_name(harness),
            Some(REMOVED_WAITS.into()),
            Self::mark(harness, cx),
            Self::restart_button(id, cx),
            cx,
        )
        .into_any_element()
    }

    /// Restarts Kitling, so the registry reads the person's harnesses again.
    fn restart_button(id: &str, cx: &Context<Self>) -> impl IntoElement {
        settings_action_button(
            SharedString::from(format!("harness-restart-{id}")),
            RESTART_NOW,
        )
        .on_click(cx.listener(|_, _, _, cx| cx.restart()))
    }

    /// The group of harnesses the person added: theirs from Add a harness, any spec they wrote
    /// by hand, those removed in this session, then the Add a harness row.
    fn render_your_own(
        &self,
        read_model: &HarnessConfigurationReadModel,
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
                        &self.catalog,
                        read_model,
                        broken_links,
                        cx,
                    )
                    .into_any_element()
                }
            });
        let add = settings_row_with_leading(
            "harness-add-row",
            ADD_A_HARNESS,
            Some(ADD_A_HARNESS_DETAIL.into()),
            div()
                .size_8()
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .bg(cx.theme().secondary)
                .child(Icon::new(IconName::Plus).text_color(cx.theme().muted_foreground)),
            settings_action_button("harness-add", ADD_HARNESS).on_click(cx.listener(
                |view, _, window, cx| {
                    view.open_sheet(None, window, cx);
                },
            )),
            cx,
        )
        .into_any_element();
        let rows = listed.chain(loaded).chain([add]).collect::<Vec<_>>();
        Self::group("harness-settings-your-own", YOUR_OWN, None).children(separated(rows))
    }

    /// The plugins a harness has that the user's others could: one row with the action, and
    /// nothing when there are none. While a move runs the row says how it goes ("Reading 19
    /// plugins…") and its action is busy.
    fn render_plugins(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let plugins = self.plugins.read(cx);
        let offers = plugins.move_offers(self.sources.read(cx).statuses());
        let progress = plugins.progress().map(str::to_owned);
        let busy = progress.is_some();
        let line = match progress {
            Some(progress) => progress,
            None => move_line(&offers)?,
        };
        let add = settings_action_button("add-plugins-to-harnesses", MOVE_INTO_KITLING)
            .loading(busy)
            .disabled(busy)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(HarnessesEvent::AddPlugins)));
        Some(
            settings_group("harness-plugins")
                .accessibility_label("Plugins")
                .child(settings_row_with_leading(
                    "harness-plugins-row",
                    line,
                    Some(move_detail(offers.len()).into()),
                    // The mark of the harness they are in now.
                    div()
                        .size_8()
                        .rounded_lg()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(cx.theme().secondary)
                        .children(
                            offers
                                .first()
                                .and_then(|offer| offer.has.first())
                                .map(|harness| harness_icon(*harness, cx.theme().mode.is_dark())),
                        ),
                    add,
                    cx,
                )),
        )
    }

    /// Asks which folder a harness whose folder changed since the last launch gets: Kitling
    /// delivers nothing to it until the person chooses.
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

    /// The built-ins grouped by installation: On this Mac (left out while none is, when Not
    /// installed says so once) and Not installed (left out while every one is on this Mac).
    fn render_installation_groups(
        catalog: &engine::harness_catalog::HarnessCatalog,
        read_model: &HarnessConfigurationReadModel,
        broken_links: &[(std::path::PathBuf, usize)],
        cx: &Context<Self>,
    ) -> (Option<AnyElement>, Option<AnyElement>) {
        let (on_this_mac, not_installed) = copy::installation_groups(catalog, read_model);
        let rows = |harnesses: Vec<HarnessId>| {
            harnesses
                .into_iter()
                .map(|harness| {
                    Self::render_harness_settings_row(
                        harness,
                        catalog,
                        read_model,
                        broken_links,
                        cx,
                    )
                    .into_any_element()
                })
                .collect::<Vec<_>>()
        };
        let none_found = on_this_mac.is_empty();
        let on_this_mac = (!none_found).then(|| {
            Self::group(
                "harness-settings-list",
                ON_THIS_MAC,
                Some(Self::group_note(ON_THIS_MAC_DETAIL, cx)),
            )
            .children(separated(rows(on_this_mac)))
            .into_any_element()
        });
        let not_installed = (!not_installed.is_empty()).then(|| {
            Self::group(
                "harness-settings-not-installed",
                NOT_INSTALLED,
                none_found.then(|| Self::group_note(NONE_FOUND_NOTE, cx)),
            )
            .children(separated(rows(not_installed)))
            .into_any_element()
        });
        (on_this_mac, not_installed)
    }

    /// The muted line under a group's heading: what On this Mac's switches do, or, under Not
    /// installed, that no harness is on this Mac yet.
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
            return ErrorState::new(
                "harness-settings-load-error",
                LOAD_FAILED,
                LOAD_FAILED_DESCRIPTION,
            )
            .when(retryable, |error| {
                error.action(
                    app_button("harness-settings-retry", ButtonRole::Neutral)
                        .label(TRY_AGAIN)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.library
                                .update(cx, |library, cx| library.reload(window, cx));
                        })),
                )
            })
            .into_any_element();
        }
        let Some(availability) = self
            .harness_availability
            .as_ref()
            .filter(|_| self.status == StatusLoad::Loaded)
        else {
            return loading_panel("harness-settings-loading", "Loading Harness settings", cx)
                .into_any_element();
        };
        let read_model = availability.read(cx).read_model();
        let root_changes = availability
            .read(cx)
            .root_changes()
            .iter()
            .map(|change| Self::render_root_change(change, cx))
            .collect::<Vec<_>>();
        let catalog = &self.catalog;
        let broken_links = self.library.read(cx).broken_link_folders(cx);
        let (on_this_mac, not_installed) =
            Self::render_installation_groups(catalog, read_model, &broken_links, cx);
        v_flex()
            .gap_6()
            .children(root_changes)
            .children(on_this_mac)
            // Directly below On this Mac.
            .children(self.render_plugins(cx))
            .children(not_installed)
            .child(self.render_your_own(read_model, &broken_links, cx))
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

/// `rows` with a line between each two.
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

    /// Hosts the page as the Settings view does: a cached child, so a draw re-renders it only
    /// once it notified.
    struct Page {
        harnesses: Entity<HarnessesView>,
        plugins: Entity<HarnessPlugins>,
    }

    impl Page {
        fn new(shell: &Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
            shell.read(cx).library_route.clone().update(cx, |route, _| {
                route.accept_status(engine::read_models::LibraryStatusReadModel::empty(
                    engine::ids::LibraryId::from_u128(1),
                ));
            });
            Self::before_status(shell, cx)
        }

        /// The page before the Library's status has loaded.
        fn before_status(shell: &Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
            let (library, settings_route) = {
                let shell = shell.read(cx);
                (shell.library.clone(), shell.settings_route.clone())
            };
            let (plugins, sources) = {
                let library = shell.read(cx).library.read(cx);
                (library.harness_plugins().clone(), library.sources().clone())
            };
            let catalog = std::sync::Arc::new(runtime::harness_catalog::current());
            let harnesses = cx.new(|cx| {
                HarnessesView::new(
                    &library,
                    settings_route,
                    plugins.clone(),
                    sources,
                    catalog,
                    cx,
                )
            });
            Self { harnesses, plugins }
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

    /// The Library's status, which the harnesses are listed from, failed to load: the page says
    /// so with a retry instead of loading forever.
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
            assert_eq!(retry.label(), Some("Try again"));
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

    /// Cursor turned off still reads Codex's skills folder while Codex is on: its row carries
    /// the presenter's line, and the writer and a reader that is on carry none.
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

    /// A plugin one harness has and another lacks shows as one row with its action.
    #[gpui::test]
    fn plugins_another_harness_could_use_show_as_one_row(cx: &mut TestAppContext) {
        cx.update(ApplicationSupervisor::install_for_test);
        cx.run_until_parked();
        let (_, page, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
        settle(cx);
        let plugins = page.read_with(cx, |page, _| page.plugins.clone());
        plugins.update(cx, |plugins, cx| {
            plugins.receive(
                vec![engine::plugin_provision::InstalledPlugin {
                    plugin: "tools".to_owned(),
                    repository: "github.com/acme/tools".to_owned(),
                    harnesses: vec![HarnessId::ClaudeCode],
                    members: 2,
                    ids: vec![(HarnessId::ClaudeCode, "tools@acme".to_owned())],
                    claude_folder: None,
                }],
                vec![HarnessId::ClaudeCode, HarnessId::Codex],
                cx,
            );
        });
        settle(cx);
        cx.update(|window, _| {
            let add = rendered_node(window, "add-plugins-to-harnesses");
            assert!(add.visible(), "{add:?}");
            assert_ne!(add.disabled(), Some(true), "{add:?}");
        });
        // While a move reads them, Move into Kitling is busy, not a button that silently does
        // nothing (the row's line says how the move goes: the busy-row verify scenario).
        plugins.update(cx, |plugins, cx| {
            plugins.set_progress(Some("Reading 1 plugin…".to_owned()), cx);
        });
        settle(cx);
        cx.update(|window, _| {
            let add = rendered_node(window, "add-plugins-to-harnesses");
            assert_eq!(add.disabled(), Some(true), "{add:?}");
        });
    }

    fn present(window: &Window, id: &str) -> bool {
        gpui_base::test_support::find(window, &[], &SharedString::from(id.to_owned()).into())
            .is_some()
    }

    /// Every harness on this Mac, full or skills-only, is under On this Mac with the same
    /// switch: a skills-only one found but never turned on is Off until the person turns it on.
    /// Every one not installed is under Not installed with its maker's page.
    #[gpui::test]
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
                Some("Off · Skills only")
            );
            assert_eq!(
                description("kiro").description(),
                Some("~/.kiro (default) · Skills only")
            );
            assert_eq!(description("copilot").description(), None, "not installed");
            assert!(present(window, "open-harness-instructions-codex"));
            assert!(
                !present(window, "open-harness-instructions-gemini"),
                "skills-only harnesses have no instructions"
            );
            for harness in ["claude-code", "cursor", "copilot", "cline", "amp"] {
                assert!(
                    present(window, &format!("settings-install-{harness}")),
                    "{harness} offers its maker's page"
                );
            }
            assert!(!present(window, "settings-install-gemini"));
            assert!(!present(window, "harness-show-more"), "nothing hidden");
            assert_eq!(
                rendered_node(window, "harness-install-note").label(),
                Some(copy::ON_THIS_MAC_DETAIL)
            );
            assert_eq!(
                rendered_node(window, "harness-add").label(),
                Some("Add harness")
            );
        });
    }

    /// A harness the person added shows under Your own with ⋯, and Restart now while the
    /// registry, read at launch, doesn't have it yet.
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
                Some("Restart now")
            );
        });
    }
}
