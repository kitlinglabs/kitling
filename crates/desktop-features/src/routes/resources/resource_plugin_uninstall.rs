//! Uninstall plugin: a plugin line's action that stops a harness loading the Resource from its
//! own plugin, by running the harness's own uninstall (`claude plugin uninstall`, `codex plugin
//! remove`) for that plugin, after asking. Kitling never writes the harness's plugin records or
//! settings itself. The whole plugin goes: every skill, agent and command in it, and its hooks
//! and MCP servers, so the alert says so.
//!
//! One runs at a time. Its line shows it running, then "Plugin uninstalled" or why not, with Try
//! again, in place of a notice. The harness's plugin records change, so the watcher's next
//! plugin observation drops the line.
//!
//! The Delete sheet offers the same uninstall for each plugin that still loads a Resource it
//! deletes: a ticked one runs once Delete is pressed, and a notice says how it ended, since the
//! sheet is gone by then.
//!
//! A harness that can turn one skill of a plugin off (Codex) needs no uninstall: Delete and
//! Turn off ask it to turn just that skill off, and Turn on to turn it on again
//! ([`ResourceRoute::switch_skills`]). Only a failure says anything; the sheet and the Turn off
//! notice already said it would happen.

use crate::routes::resources::delete_sheet_presenters::{
    SkillSwitchRequest, UninstallOffer, skill_switch_failed, uninstall_notice,
};
use crate::routes::resources::resource_presenters::{
    PluginUninstall, PluginUninstallPhase, uninstall_plugin_prompt,
};
use crate::routes::resources::resource_route::ResourceRoute;
use domain::harness::HarnessId;
use gpui::{AppContext as _, Context, PromptButton, PromptLevel, Window};
use gpui_component::{WindowExt as _, notification::Notification};

impl ResourceRoute {
    /// Asks, then uninstalls the plugin of the detail's `index`th plugin-provided Target (its
    /// position among them), when the harness's own command can.
    pub(crate) fn request_plugin_uninstall(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((harness, plugin, plugin_id, also)) = self.selected_detail().and_then(|detail| {
            let target = detail
                .targets
                .iter()
                .filter(|target| detail.plugin_providing(target.id.as_str()).is_some())
                .nth(index)?;
            let provided = detail.plugin_providing(target.id.as_str())?;
            // Another harness's plugin (Cursor loads Claude Code's) is uninstalled with that
            // harness's own command.
            let owner = provided.from.unwrap_or(target.harness);
            let id = provided.plugin_id.clone().filter(|id| {
                runtime::harness_cli::can_uninstall_plugins(owner)
                    && runtime::harness_cli::plain_plugin_id(id)
            })?;
            let mut also = Vec::new();
            for other in &detail.targets {
                let Some(loaded) = detail.plugin_providing(other.id.as_str()) else {
                    continue;
                };
                let name = runtime::harness_catalog::display_name(other.harness);
                if other.harness != owner
                    && loaded.from == Some(owner)
                    && loaded.plugin_id.as_deref() == Some(id.as_str())
                    && !also.contains(&name)
                {
                    also.push(name);
                }
            }
            Some((owner, provided.plugin.clone(), id, also))
        }) else {
            return;
        };
        if self
            .plugin_uninstall()
            .is_some_and(|running| running.phase == PluginUninstallPhase::Running)
        {
            // One runs at a time; its line keeps showing it.
            return;
        }
        let harness_name = runtime::harness_catalog::display_name(harness);
        let (title, detail) = uninstall_plugin_prompt(harness_name, &plugin, &plugin_id, &also);
        let prompt = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&detail),
            &[
                PromptButton::cancel("Cancel"),
                PromptButton::ok("Uninstall"),
            ],
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            if matches!(prompt.await, Ok(1)) {
                let _ = view.update_in(cx, |this, window, cx| {
                    this.uninstall_plugin(harness, plugin_id, window, cx);
                });
            }
        })
        .detach();
    }

    fn uninstall_plugin(
        &mut self,
        harness: HarnessId,
        plugin_id: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .plugin_uninstall()
            .is_some_and(|running| running.phase == PluginUninstallPhase::Running)
        {
            return;
        }
        self.set_plugin_uninstall(
            Some(PluginUninstall {
                harness,
                plugin_id: plugin_id.clone(),
                phase: PluginUninstallPhase::Running,
            }),
            cx,
        );
        let setup = desktop_app::host::Host::get(cx).agent_setup;
        cx.spawn_in(window, async move |view, cx| {
            let id = plugin_id.clone();
            let result = cx
                .background_spawn(async move { setup.uninstall_plugin(harness, &id) })
                .await;
            let _ = view.update(cx, |this, cx| {
                if let Err(reason) = &result {
                    tracing::warn!(%reason, "a plugin uninstall did not run");
                }
                this.set_plugin_uninstall(
                    Some(PluginUninstall {
                        harness,
                        plugin_id,
                        phase: match result {
                            Ok(()) => PluginUninstallPhase::Uninstalled,
                            Err(reason) => PluginUninstallPhase::Failed(reason),
                        },
                    }),
                    cx,
                );
            });
        })
        .detach();
    }

    pub(crate) fn set_plugin_uninstall(
        &mut self,
        uninstall: Option<PluginUninstall>,
        cx: &mut Context<Self>,
    ) {
        self.plugin_uninstall = uninstall;
        cx.notify();
    }

    /// Runs each of `offers` with the harness's own command, one after another off the main
    /// thread, and says how each ended in a notice.
    pub(crate) fn uninstall_with_notices(
        offers: Vec<UninstallOffer>,
        window: &Window,
        cx: &Context<Self>,
    ) {
        if offers.is_empty() {
            return;
        }
        let setup = desktop_app::host::Host::get(cx).agent_setup;
        cx.spawn_in(window, async move |_, cx| {
            for offer in offers {
                let run = std::sync::Arc::clone(&setup);
                let (harness, id) = (offer.harness, offer.plugin_id.clone());
                let result = cx
                    .background_spawn(async move { run.uninstall_plugin(harness, &id) })
                    .await;
                if let Err(reason) = &result {
                    tracing::warn!(%reason, "a plugin uninstall did not run");
                }
                let notice = uninstall_notice(&offer, result.as_ref().err().map(String::as_str));
                let _ = cx.update(|window, cx| {
                    window.push_notification(
                        if result.is_ok() {
                            Notification::success(notice)
                        } else {
                            Notification::error(notice)
                        },
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// Asks each harness of `switches` to turn that plugin skill off or on, one after another
    /// off the main thread; a notice says each that failed.
    pub(crate) fn switch_skills(
        switches: Vec<SkillSwitchRequest>,
        window: &Window,
        cx: &Context<Self>,
    ) {
        if switches.is_empty() {
            return;
        }
        let setup = desktop_app::host::Host::get(cx).agent_setup;
        cx.spawn_in(window, async move |_, cx| {
            for switch in switches {
                let run = std::sync::Arc::clone(&setup);
                let (harness, name, enabled) =
                    (switch.harness, switch.name.clone(), switch.enabled);
                let result = cx
                    .background_spawn(
                        async move { run.switch_plugin_skill(harness, &name, enabled) },
                    )
                    .await;
                let Err(reason) = result else {
                    continue;
                };
                tracing::warn!(%reason, "a plugin skill was not switched");
                let _ = cx.update(|window, cx| {
                    window.push_notification(
                        Notification::error(skill_switch_failed(&switch, &reason)),
                        cx,
                    );
                });
            }
        })
        .detach();
    }
}
