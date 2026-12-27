//! The harnesses' user-scope plugins as the Library sees them, and a Project's team plugins.
//!
//! Kitling brings the harnesses' plugins in on its own (`library_backend`'s `plugin_adoption`);
//! the picker offers team plugins to the user's other harnesses.

use crate::routes::discover::discover_presenters::{PluginOffer, harness_names};
use crate::routes::discover::install::install_controller::InstallFlow;
use crate::routes::discover::install::one_click_install::{
    Replaced, UNDO_REPLACE, UndoReplace, replaced_words, say_undo_refused, undo_words,
};
use desktop_app::library_queries::HarnessPluginsRead;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::sheet_footer::sheet_footer;
use desktop_ui::primitives::status::{muted_line, text_line};
use domain::harness::HarnessId;
use domain::identifiers::UpstreamSourceId;
use domain::trust::visible_text;
use engine::plugin_provision::HarnessPluginsReport;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, Role, SharedString, Subscription, WeakEntity,
    Window, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{Disableable as _, checkbox::Checkbox, h_flex, v_flex};
use runtime::sources::harness_plugins::HarnessPluginSource;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;

pub(crate) const ADD_PLUGINS_TITLE: &str = "Add plugins to your other harnesses";
const EACH_REVIEWED: &str =
    "Adds their skills, agents, and commands and follows each source in Settings › Sources.";
use crate::presenters::{CANCEL, TRY_AGAIN, counted};

#[derive(Default)]
pub(crate) struct HarnessPlugins {
    read: Option<Arc<HarnessPluginsRead>>,
}

impl HarnessPlugins {
    pub(crate) fn receive(&mut self, read: Arc<HarnessPluginsRead>, cx: &mut Context<Self>) {
        if self
            .read
            .as_ref()
            .is_none_or(|shown| !Arc::ptr_eq(shown, &read) && **shown != *read)
        {
            self.read = Some(read);
            cx.notify();
        }
    }

    pub(crate) fn report(&self) -> Option<&HarnessPluginsReport> {
        self.read.as_ref().map(|read| &read.report)
    }

    pub(crate) fn source(&self, source_id: &UpstreamSourceId) -> Option<&HarnessPluginSource> {
        self.read
            .as_ref()?
            .sources
            .iter()
            .find(|source| &source.source_id == source_id)
    }
}

pub(crate) fn reading_progress(current: usize, total: usize) -> String {
    if total == 1 {
        "Reading 1 plugin…".to_owned()
    } else {
        format!("Reading {current} of {total} plugins…")
    }
}

fn receiving(offers: &[PluginOffer]) -> Vec<HarnessId> {
    let mut harnesses = Vec::new();
    for harness in offers
        .iter()
        .flat_map(|offer| offer.missing.iter().copied())
    {
        if !harnesses.contains(&harness) {
            harnesses.push(harness);
        }
    }
    harnesses
}

fn declared(offers: &[PluginOffer]) -> Vec<HarnessId> {
    let mut harnesses = Vec::new();
    for harness in offers
        .iter()
        .flat_map(|offer| offer.declared_by.iter().copied())
    {
        if !harnesses.contains(&harness) {
            harnesses.push(harness);
        }
    }
    harnesses
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QueueFailure {
    pub(crate) offer: PluginOffer,
    pub(crate) line: String,
}

/// A plugin the queue brought over: `whole` when it left nothing behind and every member
/// works, otherwise only in part.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QueueAdded {
    /// Untrusted text.
    pub(crate) plugin: String,
    pub(crate) whole: bool,
}

/// How a queue of plugins ended, said once rather than once per plugin.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct QueueSummary {
    pub(crate) total: usize,
    pub(crate) added: Vec<QueueAdded>,
    pub(crate) kept: usize,
    pub(crate) failed: Vec<QueueFailure>,
    pub(crate) replaced: Vec<Replaced>,
}

impl QueueSummary {
    pub(crate) const fn added(&self) -> usize {
        self.added.len()
    }

    fn partial(&self) -> usize {
        self.added.iter().filter(|added| !added.whole).count()
    }

    fn counts(&self) -> String {
        let added = self.added();
        let mut counts = if self.failed.is_empty() && self.kept == 0 && added == self.total {
            match added {
                1 => "Added 1 plugin".to_owned(),
                many => format!("Added {many} plugins"),
            }
        } else {
            format!("Added {added} of {}", self.total)
        };
        let partial = self.partial();
        if partial > 0 {
            let _ = write!(counts, " ({partial} in part)");
        }
        if self.kept > 0 {
            let _ = write!(counts, ", {} kept yours", self.kept);
        }
        if !self.failed.is_empty() {
            let _ = write!(counts, ", {} couldn't be added", self.failed.len());
        }
        counts
    }

    pub(crate) fn line(&self) -> String {
        let counts = self.counts();
        match replaced_words(&self.replaced) {
            Some(words) => format!("{counts}, {words}"),
            None => counts,
        }
    }

    pub(crate) const fn undoable(&self, undo: UndoReplace) -> bool {
        !self.replaced.is_empty() && undo.pending()
    }

    pub(crate) fn added_lines(&self) -> Vec<String> {
        self.added
            .iter()
            .map(|added| {
                let part = if added.whole { "" } else { " in part" };
                format!("{}: Added{part}", visible_text(&added.plugin))
            })
            .collect()
    }

    pub(crate) fn failure_lines(&self) -> Vec<String> {
        self.failed
            .iter()
            .map(|failure| format!("{}: {}", visible_text(&failure.offer.plugin), failure.line))
            .collect()
    }

    pub(crate) fn failed_offers(&self) -> Vec<PluginOffer> {
        self.failed
            .iter()
            .map(|failure| failure.offer.clone())
            .collect()
    }

    pub(crate) fn retry_label(&self) -> String {
        format!("Try the {} that couldn't be added again", self.failed.len())
    }
}

fn add_label(count: usize) -> String {
    format!("Add {}", counted(count, "plugin", "plugins"))
}

pub(crate) struct PluginPicker {
    offers: Vec<PluginOffer>,
    chosen: BTreeSet<String>,
    project_name: Option<String>,
}

impl PluginPicker {
    pub(crate) fn new(offers: Vec<PluginOffer>, project_name: Option<String>) -> Self {
        let chosen = offers.iter().map(PluginOffer::key).collect();
        Self {
            offers,
            chosen,
            project_name,
        }
    }

    pub(crate) fn title(&self) -> String {
        let to = receiving(&self.offers);
        if to.is_empty() {
            ADD_PLUGINS_TITLE.to_owned()
        } else {
            format!("Add plugins to {}", harness_names(&to))
        }
    }

    fn toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.chosen.remove(key) {
            self.chosen.insert(key.to_owned());
        }
        cx.notify();
    }

    pub(crate) fn chosen(&self) -> Vec<PluginOffer> {
        self.offers
            .iter()
            .filter(|offer| self.chosen.contains(&offer.key()))
            .cloned()
            .collect()
    }

    fn intro(&self) -> String {
        let to = receiving(&self.offers);
        if to.is_empty() {
            return EACH_REVIEWED.to_owned();
        }
        let from = declared(&self.offers);
        let pronoun = if self.offers.len() == 1 {
            "its"
        } else {
            "their"
        };
        let scope = self
            .project_name
            .as_deref()
            .map_or_else(String::new, |project| {
                format!(" to {}", visible_text(project))
            });
        let stay = if from.is_empty() {
            String::new()
        } else if from.iter().any(|harness| to.contains(harness)) {
            " Hooks and MCP servers stay in their original harness.".to_owned()
        } else {
            format!(" Hooks and MCP servers stay in {}.", harness_names(&from))
        };
        format!(
            "Adds {pronoun} skills, agents, and commands{scope} for {} and follows the source in Settings › Sources.{stay}",
            harness_names(&to)
        )
    }
}

pub(crate) struct PluginPickerView {
    picker: Entity<PluginPicker>,
    focus: FocusHandle,
    _picker_changed: Subscription,
}

impl PluginPickerView {
    pub(crate) fn new(picker: Entity<PluginPicker>, cx: &mut Context<Self>) -> Self {
        Self {
            _picker_changed: cx.observe(&picker, |_, _, cx| cx.notify()),
            picker,
            focus: cx.focus_handle(),
        }
    }

    pub(crate) fn add(
        picker: &Entity<PluginPicker>,
        controller: &WeakEntity<InstallFlow>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let chosen = picker.read(cx).chosen();
        if chosen.is_empty() {
            return;
        }
        let _ = controller.update(cx, |controller, cx| {
            controller.close_sheet(crate::shell::sheet_dialogs::Sheet::PluginPicker, cx);
            controller.start_plugin_queue(chosen, window, cx);
        });
    }
}

impl Focusable for PluginPickerView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PluginPickerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let picker = self.picker.read(cx);
        let targets = receiving(&picker.offers);
        let mixed = targets.len() > 1 && picker.offers.iter().any(|offer| offer.missing != targets);
        let rows = picker.offers.iter().map(|offer| {
            let key = offer.key();
            let toggle = self.picker.clone();
            let toggled = key.clone();
            let detail = offer.source_detail();
            h_flex()
                .id(SharedString::from(format!("plugin-pick-{key}")))
                .w_full()
                .gap_3()
                .items_start()
                .justify_between()
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap_1()
                        .child(
                            Checkbox::new(SharedString::from(format!("plugin-pick-{key}-box")))
                                .label(visible_text(&offer.plugin))
                                .checked(picker.chosen.contains(&key))
                                .on_click(move |_, _, cx| {
                                    toggle.update(cx, |picker, cx| picker.toggle(&toggled, cx));
                                }),
                        )
                        .child(
                            muted_line(
                                SharedString::from(format!("plugin-pick-{key}-source")),
                                detail,
                                cx,
                            )
                            .pl(px(22.)),
                        ),
                )
                // Only when plugins go to different harnesses does each say where.
                .when(mixed, |this| {
                    this.child(muted_line(
                        SharedString::from(format!("plugin-pick-{key}-where")),
                        offer.full(),
                        cx,
                    ))
                })
        });
        let intro = picker.intro();
        v_flex()
            .id("plugin-picker")
            .role(Role::Group)
            .aria_label("Plugins")
            .track_focus(&self.focus)
            .gap(px(16.))
            .child(muted_line("plugin-picker-intro", intro, cx))
            .child(
                v_flex()
                    .id("plugin-picker-list")
                    .role(Role::Group)
                    .aria_label("Plugins")
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .gap_3()
                    .children(rows),
            )
    }
}

pub(crate) struct PluginPickerFooter {
    picker: Entity<PluginPicker>,
    controller: WeakEntity<InstallFlow>,
    _picker_changed: Subscription,
}

impl PluginPickerFooter {
    pub(crate) fn new(
        picker: Entity<PluginPicker>,
        controller: WeakEntity<InstallFlow>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            _picker_changed: cx.observe(&picker, |_, _, cx| cx.notify()),
            picker,
            controller,
        }
    }
}

impl Render for PluginPickerFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let picker = self.picker.read(cx);
        let count = picker.chosen.len();
        let label = add_label(count);
        let add_picker = self.picker.clone();
        let controller = self.controller.clone();
        let cancel = self.controller.clone();
        sheet_footer()
            .child(
                app_button("plugin-picker-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(move |_, _, cx| {
                        let _ = cancel.update(cx, |controller, cx| {
                            controller
                                .close_sheet(crate::shell::sheet_dialogs::Sheet::PluginPicker, cx);
                        });
                    }),
            )
            .child(
                app_button("plugin-picker-add", ButtonRole::Primary)
                    .label(label)
                    .disabled(count == 0)
                    .on_click(move |_, window, cx| {
                        let _ = crate::shell::native_sheet::with_host_window(
                            window,
                            cx,
                            |window, cx| {
                                PluginPickerView::add(&add_picker, &controller, window, cx);
                            },
                        );
                    }),
            )
    }
}

const CLOSE: &str = "Close";

pub(crate) struct QueueSummaryView {
    summary: QueueSummary,
    focus: FocusHandle,
}

impl QueueSummaryView {
    pub(crate) fn new(summary: QueueSummary, cx: &Context<Self>) -> Self {
        Self {
            summary,
            focus: cx.focus_handle(),
        }
    }
}

impl Focusable for QueueSummaryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for QueueSummaryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let line: SharedString = self.summary.line().into();
        let lines = |id: &'static str, lines: Vec<String>| {
            lines
                .into_iter()
                .enumerate()
                .map(move |(index, line)| text_line((id, index), line).text_sm())
        };
        let added = self.summary.added_lines();
        v_flex()
            .id("queue-summary")
            .role(Role::Group)
            .aria_label("Summary")
            .track_focus(&self.focus)
            .gap(px(16.))
            .child(muted_line("queue-summary-line", line, cx))
            .child(
                v_flex()
                    .id("queue-summary-failures")
                    .test_support()
                    .role(Role::Group)
                    .aria_label("Couldn't come over")
                    .gap_2()
                    .children(lines("queue-summary-failure", self.summary.failure_lines())),
            )
            .when(!added.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("queue-summary-added")
                        .test_support()
                        .role(Role::Group)
                        .aria_label("Came over")
                        .gap_2()
                        .children(lines("queue-summary-added-plugin", added)),
                )
            })
    }
}

pub(crate) struct QueueSummaryFooter {
    summary: QueueSummary,
    controller: WeakEntity<InstallFlow>,
    undo: UndoReplace,
}

impl QueueSummaryFooter {
    pub(crate) const fn new(summary: QueueSummary, controller: WeakEntity<InstallFlow>) -> Self {
        Self {
            summary,
            controller,
            undo: UndoReplace::Offered,
        }
    }

    fn undo_replace(
        footer: &WeakEntity<Self>,
        controller: &WeakEntity<InstallFlow>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(replaced) = footer
            .update(cx, |footer, cx| {
                footer.undo = UndoReplace::Undoing;
                cx.notify();
                footer.summary.replaced.clone()
            })
            .ok()
        else {
            return;
        };
        let footer = footer.clone();
        let _ = controller.update(cx, |controller, cx| {
            controller.undo_replace(
                replaced,
                Box::new(move |_, result, window, cx| {
                    let undo = UndoReplace::after(&result);
                    let left = result.err().map(|left| {
                        say_undo_refused(left.refused, window, cx);
                        left.replaced
                    });
                    let _ = footer.update(cx, |footer, cx| {
                        footer.undo = undo;
                        if let Some(left) = left {
                            footer.summary.replaced = left;
                        }
                        cx.notify();
                    });
                }),
                window,
                cx,
            );
        });
    }
}

impl Render for QueueSummaryFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let close = self.controller.clone();
        let retry = self.controller.clone();
        let undo_controller = self.controller.clone();
        let footer = cx.weak_entity();
        let summary = self.summary.clone();
        let undo = self.undo;
        // Undoing, or done: said where the button was. Failed: a notification said why, and
        // the button is offered again.
        let undo_state = match undo {
            UndoReplace::Undoing | UndoReplace::Done => undo_words(&self.summary.replaced, undo),
            UndoReplace::Offered | UndoReplace::Failed => None,
        };
        sheet_footer()
            .when_some(undo_state, |this, line| {
                let line = SharedString::from(line);
                this.child(muted_line("queue-summary-undo-state", line, cx))
            })
            .when(self.summary.undoable(undo), |this| {
                this.child(
                    app_button("queue-summary-undo-replace", ButtonRole::Neutral)
                        .label(UNDO_REPLACE)
                        .on_click(move |_, window, cx| {
                            let _ = crate::shell::native_sheet::with_host_window(
                                window,
                                cx,
                                |window, cx| {
                                    Self::undo_replace(&footer, &undo_controller, window, cx);
                                },
                            );
                        }),
                )
            })
            .child(
                app_button("queue-summary-close", ButtonRole::Neutral)
                    .label(CLOSE)
                    .on_click(move |_, _, cx| {
                        let _ = close.update(cx, |controller, cx| {
                            controller
                                .close_sheet(crate::shell::sheet_dialogs::Sheet::QueueSummary, cx);
                        });
                    }),
            )
            .when(!self.summary.failed.is_empty(), |this| {
                this.child(
                    app_button("queue-summary-retry", ButtonRole::Primary)
                        .label(TRY_AGAIN)
                        .accessibility_label(self.summary.retry_label())
                        .on_click(move |_, window, cx| {
                            let _ = crate::shell::native_sheet::with_host_window(
                                window,
                                cx,
                                |window, cx| {
                                    let _ = retry.update(cx, |controller, cx| {
                                        controller.close_sheet(
                                            crate::shell::sheet_dialogs::Sheet::QueueSummary,
                                            cx,
                                        );
                                        controller.retry_plugin_queue(&summary, undo, window, cx);
                                    });
                                },
                            );
                        }),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(plugin: &str, missing: &[HarnessId]) -> PluginOffer {
        PluginOffer {
            plugin: plugin.to_owned(),
            repository: "github.com/acme/tools".to_owned(),
            declared_by: vec![HarnessId::ClaudeCode],
            missing: missing.to_vec(),
        }
    }

    #[gpui::test]
    fn the_picker_starts_with_everything_chosen(cx: &mut gpui::TestAppContext) {
        let picker = cx.new(|_| {
            PluginPicker::new(
                vec![
                    offer("a", &[HarnessId::Cursor]),
                    offer("b", &[HarnessId::Cursor]),
                ],
                Some("ember".to_owned()),
            )
        });
        picker.update(cx, |picker, cx| {
            assert_eq!(picker.chosen().len(), 2);
            assert_eq!(picker.title(), "Add plugins to Cursor");
            assert_eq!(
                picker.intro(),
                "Adds their skills, agents, and commands to ember for Cursor and follows the source in Settings › Sources. Hooks and MCP servers stay in Claude Code."
            );
            let first = picker.offers[0].key();
            picker.toggle(&first, cx);
            assert_eq!(picker.chosen().len(), 1);
        });
        assert_eq!(add_label(1), "Add 1 plugin");
    }

    fn failure(plugin: &str, line: &str) -> QueueFailure {
        QueueFailure {
            offer: offer(plugin, &[]),
            line: line.to_owned(),
        }
    }

    fn added(count: usize) -> Vec<QueueAdded> {
        (0..count)
            .map(|index| QueueAdded {
                plugin: format!("m{index}"),
                whole: true,
            })
            .collect()
    }

    #[test]
    fn the_queue_summary_counts_and_names_each_failure() {
        let summary = QueueSummary {
            total: 19,
            added: added(12),
            failed: (0..7)
                .map(|index| failure(&format!("p{index}"), "Couldn't install. Nothing changed."))
                .collect(),
            ..QueueSummary::default()
        };
        assert_eq!(summary.line(), "Added 12 of 19, 7 couldn't be added");
        assert_eq!(
            summary.failure_lines()[0],
            "p0: Couldn't install. Nothing changed."
        );
        assert_eq!(
            summary
                .failed_offers()
                .iter()
                .map(|offer| offer.plugin.as_str())
                .collect::<Vec<_>>(),
            ["p0", "p1", "p2", "p3", "p4", "p5", "p6"]
        );
        assert_eq!(
            summary.retry_label(),
            "Try the 7 that couldn't be added again"
        );
        let all = QueueSummary {
            total: 3,
            added: added(3),
            ..QueueSummary::default()
        };
        assert_eq!(all.line(), "Added 3 plugins");
        let one = QueueSummary {
            total: 1,
            added: added(1),
            ..all.clone()
        };
        assert_eq!(one.line(), "Added 1 plugin");
        let closed = QueueSummary {
            total: 3,
            added: added(2),
            ..all
        };
        assert_eq!(closed.line(), "Added 2 of 3");
    }

    #[test]
    fn counts_say_kept_and_partial_installs() {
        let mut came_over = added(13);
        for added in came_over.iter_mut().take(3) {
            added.whole = false;
        }
        let summary = QueueSummary {
            total: 19,
            added: came_over,
            kept: 2,
            failed: (0..4)
                .map(|index| failure(&format!("p{index}"), "Couldn't find this plugin"))
                .collect(),
            replaced: Vec::new(),
        };
        assert_eq!(
            summary.line(),
            "Added 13 of 19 (3 in part), 2 kept yours, 4 couldn't be added"
        );
        assert_eq!(summary.added_lines()[0], "m0: Added in part");
        assert_eq!(summary.added_lines()[12], "m12: Added");
    }

    fn replaced(name: &str) -> Replaced {
        Replaced {
            resource_id: desktop_app::test_id::<domain::identifiers::ResourceId>(name),
            name: name.to_owned(),
            before: None,
            installed: None,
        }
    }

    #[test]
    fn the_queue_summary_says_what_replace_replaced() {
        let summary = QueueSummary {
            total: 3,
            added: added(3),
            replaced: vec![replaced("study")],
            ..QueueSummary::default()
        };
        assert_eq!(summary.line(), "Added 3 plugins, study replaced");
        for (undo, undoable) in [
            (UndoReplace::Offered, true),
            (UndoReplace::Undoing, false),
            (UndoReplace::Done, false),
            (UndoReplace::Failed, true),
        ] {
            assert_eq!(summary.undoable(undo), undoable, "{undo:?}");
        }
        let nothing_replaced = QueueSummary {
            replaced: Vec::new(),
            ..summary
        };
        assert!(!nothing_replaced.undoable(UndoReplace::Offered));
    }
}
