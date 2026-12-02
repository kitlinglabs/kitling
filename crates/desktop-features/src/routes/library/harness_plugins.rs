//! Plugins installed directly in a harness, which Kitling can move into the Library and give to
//! every harness, and a Project's team plugins. They
//! are not Library Resources: a harness scan never imports a harness's plugins. Settings ›
//! Harnesses offers the move, and so does the moment a harness is added; the picker chooses
//! which, and each then installs in one click in turn, its permissions asked once in the dialog
//! adding opens, as any install's are.

use crate::routes::discover::discover_presenters::{PluginOffer, harness_names, move_offers};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::library::library_session_controller::one_click::{
    Replaced, UNDO_REPLACE, UndoReplace, replaced_words, say_undo_refused, undo_words,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{muted_line, text_line};
use domain::harness::HarnessId;
use domain::trust::visible_text;
use engine::plugin_provision::InstalledPlugin;
use engine::upstream::UpstreamSourceStatus;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, Role, SharedString, Subscription, WeakEntity,
    Window, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{Disableable as _, checkbox::Checkbox, h_flex, v_flex};
use std::collections::BTreeSet;
use std::fmt::Write as _;

/// The picker's title when nothing was just added.
pub(crate) const ADD_PLUGINS_TITLE: &str = "Add plugins to your other harnesses";
/// What the picker says each choice leads to, when they go to different harnesses.
const EACH_REVIEWED: &str = "Anything to decide is asked once, before any of them install.";
const CANCEL: &str = "Cancel";
/// Settings' action, and the picker's title, for moving plugins into Kitling.
pub(crate) const MOVE_INTO_KITLING: &str = "Move into Kitling";
pub(crate) const MOVE_TITLE: &str = "Move plugins into Kitling";
/// Settings' line under the plugins, what moving gives: "Kitling can give it to all your
/// harnesses." for one plugin, "them" for several.
pub(crate) const fn move_detail(count: usize) -> &'static str {
    if count == 1 {
        "Kitling can give it to all your harnesses."
    } else {
        "Kitling can give them to all your harnesses."
    }
}
/// What moving does, in one sentence.
const MOVE_INTRO: &str =
    "Kitling installs each for all your harnesses, after one review of anything to decide.";

/// The plugins a harness has and the harnesses this user has now, as last read, what a running
/// queue is doing, and how the last queue Setup started ended, which Setup's Move into Kitling
/// row says in place, with where its Undo replace stands.
#[derive(Default)]
pub(crate) struct HarnessPlugins {
    installed: Vec<InstalledPlugin>,
    harnesses: Vec<HarnessId>,
    progress: Option<String>,
    summary: Option<QueueSummary>,
    undo: UndoReplace,
}

impl HarnessPlugins {
    pub(crate) fn receive(
        &mut self,
        installed: Vec<InstalledPlugin>,
        harnesses: Vec<HarnessId>,
        cx: &mut Context<Self>,
    ) {
        self.installed = installed;
        self.harnesses = harnesses;
        cx.notify();
    }

    /// Each plugin a harness installed that the Library does not follow yet.
    pub(crate) fn move_offers(&self, sources: &[UpstreamSourceStatus]) -> Vec<PluginOffer> {
        move_offers(&self.installed, &self.harnesses, sources)
    }

    /// What a running queue is doing ([`queue_progress`]), while it reads or installs.
    pub(crate) fn progress(&self) -> Option<&str> {
        self.progress.as_deref()
    }

    pub(crate) fn set_progress(&mut self, progress: Option<String>, cx: &mut Context<Self>) {
        if self.progress != progress {
            self.progress = progress;
            cx.notify();
        }
    }

    /// How the last queue said in place ended, until another starts.
    pub(crate) const fn summary(&self) -> Option<&QueueSummary> {
        self.summary.as_ref()
    }

    /// Says `summary` in place; its Undo replace starts offered.
    pub(crate) fn set_summary(&mut self, summary: Option<QueueSummary>, cx: &mut Context<Self>) {
        self.summary = summary;
        self.undo = UndoReplace::Offered;
        cx.notify();
    }

    /// Where Undo replace of the summary said in place stands.
    pub(crate) const fn undo(&self) -> UndoReplace {
        self.undo
    }

    pub(crate) fn set_undo(&mut self, undo: UndoReplace, cx: &mut Context<Self>) {
        self.undo = undo;
        cx.notify();
    }
}

/// What a running queue says it is doing: "Reading 19 plugins…" while it reads them, then
/// "Moving 12 plugins…" (or "Adding", outside a move) while it `installs`.
pub(crate) fn queue_progress(installs: bool, moving: bool, count: usize) -> String {
    let verb = match (installs, moving) {
        (false, _) => "Reading",
        (true, true) => "Moving",
        (true, false) => "Adding",
    };
    let noun = if count == 1 { "plugin" } else { "plugins" };
    format!("{verb} {count} {noun}…")
}

/// What the review sheet says while the chosen plugins are read: "Reading 7 of 19 plugins…",
/// or "Reading 1 plugin…" for one.
pub(crate) fn reading_progress(current: usize, total: usize) -> String {
    if total == 1 {
        queue_progress(false, false, 1)
    } else {
        format!("Reading {current} of {total} plugins…")
    }
}

/// Every harness that would receive one of `offers`, in the order first named.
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

/// The line Settings shows above Move into Kitling: "3 plugins are installed by Claude Code",
/// or "release-tools is installed by Claude Code".
pub(crate) fn move_line(offers: &[PluginOffer]) -> Option<String> {
    let first = offers.first()?;
    let mut has = Vec::new();
    for harness in offers.iter().flat_map(|offer| offer.has.iter().copied()) {
        if !has.contains(&harness) {
            has.push(harness);
        }
    }
    let subject = match offers.len() {
        1 => format!("{} is", visible_text(&first.plugin)),
        many => format!("{many} plugins are"),
    };
    Some(format!("{subject} installed by {}", harness_names(&has)))
}

/// Where a queue of plugins says how it went once it ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SummaryPlace {
    /// On the row that started it (Setup's Move into Kitling row).
    InPlace,
    /// In one summary sheet (Settings, the Library).
    Sheet,
}

/// A plugin the queue could not bring over, and why, in plain words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QueueFailure {
    pub(crate) offer: PluginOffer,
    pub(crate) line: String,
}

/// A plugin the queue brought over: `whole` when it left nothing behind and every member
/// works, otherwise only in part.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QueueMoved {
    /// Its name. Untrusted text.
    pub(crate) plugin: String,
    pub(crate) whole: bool,
}

/// How a queue of plugins ended, said once rather than once per plugin.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct QueueSummary {
    /// Moving into Kitling, rather than adding to other harnesses.
    pub(crate) moving: bool,
    /// How many plugins were chosen (a Try again keeps the first queue's count).
    pub(crate) total: usize,
    /// The ones that installed, whole or in part, in the order chosen.
    pub(crate) moved: Vec<QueueMoved>,
    /// How many the person kept their own of, so nothing was added.
    pub(crate) kept: usize,
    /// The ones that could not, in the order chosen.
    pub(crate) failed: Vec<QueueFailure>,
    /// The person's own that Replace replaced, which Undo replace puts back: this queue's, and
    /// when it is a Try again, the earlier queue's not undone yet.
    pub(crate) replaced: Vec<Replaced>,
}

impl QueueSummary {
    const fn words(&self) -> (&'static str, &'static str) {
        if self.moving {
            ("Moved", "couldn't move")
        } else {
            ("Added", "couldn't be added")
        }
    }

    /// How many installed, whole or in part.
    pub(crate) const fn added(&self) -> usize {
        self.moved.len()
    }

    /// How many installed only in part.
    pub(crate) fn partial(&self) -> usize {
        self.moved.iter().filter(|moved| !moved.whole).count()
    }

    /// "Moved 13 of 19 (2 in part) · 2 kept yours · 4 couldn't move", "Moved 3 plugins", or
    /// "Moved 2 of 3" when the rest were closed.
    fn counts(&self) -> String {
        let (verb, couldnt) = self.words();
        let added = self.added();
        let mut counts = if self.failed.is_empty() && self.kept == 0 && added == self.total {
            match added {
                1 => format!("{verb} 1 plugin"),
                many => format!("{verb} {many} plugins"),
            }
        } else {
            format!("{verb} {added} of {}", self.total)
        };
        let partial = self.partial();
        if partial > 0 {
            let _ = write!(counts, " ({partial} in part)");
        }
        if self.kept > 0 {
            let _ = write!(counts, " · {} kept yours", self.kept);
        }
        if !self.failed.is_empty() {
            let _ = write!(counts, " · {} {couldnt}", self.failed.len());
        }
        counts
    }

    /// [`Self::counts`], then which of the person's own Replace replaced: "Moved 3 plugins ·
    /// study replaced".
    pub(crate) fn line(&self) -> String {
        let counts = self.counts();
        match replaced_words(&self.replaced) {
            Some(words) => format!("{counts} · {words}"),
            None => counts,
        }
    }

    /// The line said in place, once Undo replace stands at `undo`: "Putting your study back…",
    /// "Moved 3 plugins · your study is back", or that it couldn't.
    pub(crate) fn line_after(&self, undo: UndoReplace) -> String {
        if self.replaced.is_empty() {
            return self.line();
        }
        match (undo, undo_words(&self.replaced, undo)) {
            (UndoReplace::Done, Some(words)) => format!("{} · {words}", self.counts()),
            (_, Some(words)) => words,
            (_, None) => self.line(),
        }
    }

    /// Whether Undo replace is offered at `undo`: Replace replaced some of the person's own,
    /// and they are not back yet.
    pub(crate) const fn undoable(&self, undo: UndoReplace) -> bool {
        !self.replaced.is_empty() && undo.pending()
    }

    /// Each plugin that came over: "deslop: Moved", or "release-tools: Moved in part" when
    /// some of it could not come over.
    pub(crate) fn moved_lines(&self) -> Vec<String> {
        let verb = self.words().0;
        self.moved
            .iter()
            .map(|moved| {
                let part = if moved.whole { "" } else { " in part" };
                format!("{}: {verb}{part}", visible_text(&moved.plugin))
            })
            .collect()
    }

    /// Each failure: "release-tools: Couldn't install. Nothing changed."
    pub(crate) fn failure_lines(&self) -> Vec<String> {
        self.failed
            .iter()
            .map(|failure| format!("{}: {}", visible_text(&failure.offer.plugin), failure.line))
            .collect()
    }

    /// The plugins Try again brings over: only the ones that failed.
    pub(crate) fn failed_offers(&self) -> Vec<PluginOffer> {
        self.failed
            .iter()
            .map(|failure| failure.offer.clone())
            .collect()
    }

    /// Try again's accessible name: "Try the 7 that couldn't move again".
    pub(crate) fn retry_label(&self) -> String {
        format!(
            "Try the {} that {} again",
            self.failed.len(),
            self.words().1
        )
    }
}

/// "Move 3 plugins", or "Move 1 plugin".
fn move_label(count: usize) -> String {
    if count == 1 {
        "Move 1 plugin".to_owned()
    } else {
        format!("Move {count} plugins")
    }
}

/// "Add 3 plugins", or "Add 1 plugin".
fn add_label(count: usize) -> String {
    if count == 1 {
        "Add 1 plugin".to_owned()
    } else {
        format!("Add {count} plugins")
    }
}

/// The picker: which of the offered plugins to bring over. All start chosen.
pub(crate) struct PluginPicker {
    offers: Vec<PluginOffer>,
    chosen: BTreeSet<String>,
    /// The harnesses just added, when the picker opened because of them.
    added: Vec<HarnessId>,
    /// Moving the plugins into Kitling (Settings), rather than adding them to other harnesses.
    moving: bool,
    /// Where the queue the picker starts says how it went.
    place: SummaryPlace,
}

impl PluginPicker {
    pub(crate) fn new(offers: Vec<PluginOffer>, added: Vec<HarnessId>) -> Self {
        let chosen = offers.iter().map(PluginOffer::key).collect();
        Self {
            offers,
            chosen,
            added,
            moving: false,
            place: SummaryPlace::Sheet,
        }
    }

    /// A picker that moves the plugins into Kitling, its queue's summary said at `place`.
    pub(crate) fn moving(offers: Vec<PluginOffer>, place: SummaryPlace) -> Self {
        Self {
            moving: true,
            place,
            ..Self::new(offers, Vec::new())
        }
    }

    /// "Bring your plugins to Cursor?" after Cursor was added; otherwise [`ADD_PLUGINS_TITLE`].
    pub(crate) fn title(&self) -> String {
        if self.moving {
            MOVE_TITLE.to_owned()
        } else if self.added.is_empty() {
            ADD_PLUGINS_TITLE.to_owned()
        } else {
            format!("Bring your plugins to {}?", harness_names(&self.added))
        }
    }

    fn toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.chosen.remove(key) {
            self.chosen.insert(key.to_owned());
        }
        cx.notify();
    }

    /// The chosen plugins, in the order shown.
    pub(crate) fn chosen(&self) -> Vec<PluginOffer> {
        self.offers
            .iter()
            .filter(|offer| self.chosen.contains(&offer.key()))
            .cloned()
            .collect()
    }

    /// One sentence: where they go, when every plugin goes to the same harnesses, and that each
    /// is reviewed.
    fn intro(&self) -> String {
        if self.moving {
            return MOVE_INTRO.to_owned();
        }
        let receiving = receiving(&self.offers);
        if self.offers.iter().all(|offer| offer.missing == receiving) {
            format!(
                "Each goes to {}, after one review of anything to decide.",
                harness_names(&receiving)
            )
        } else {
            EACH_REVIEWED.to_owned()
        }
    }
}

/// The picker sheet: a sentence and a checkbox per plugin. Its [`PluginPickerFooter`] holds
/// Cancel and Add.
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

    /// Add: closes the picker and starts bringing the chosen plugins over.
    pub(crate) fn add(
        picker: &Entity<PluginPicker>,
        controller: &WeakEntity<LibrarySessionController>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (chosen, moving, place) = {
            let picker = picker.read(cx);
            (picker.chosen(), picker.moving, picker.place)
        };
        if chosen.is_empty() {
            return;
        }
        let _ = controller.update(cx, |controller, cx| {
            controller.close_sheet(super::sheet_dialogs::Sheet::PluginPicker, window, cx);
            controller.start_plugin_queue(chosen, moving, place, window, cx);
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
        let mixed = !picker.moving
            && receiving(&picker.offers).len() > 1
            && picker
                .offers
                .iter()
                .any(|offer| offer.missing != receiving(&picker.offers));
        let rows = picker.offers.iter().map(|offer| {
            let key = offer.key();
            let toggle = self.picker.clone();
            let toggled = key.clone();
            h_flex()
                .id(SharedString::from(format!("plugin-pick-{key}")))
                .w_full()
                .gap_2()
                .items_center()
                .justify_between()
                .child(
                    Checkbox::new(SharedString::from(format!("plugin-pick-{key}-box")))
                        .label(visible_text(&offer.plugin))
                        .checked(picker.chosen.contains(&key))
                        .on_click(move |_, _, cx| {
                            toggle.update(cx, |picker, cx| picker.toggle(&toggled, cx));
                        }),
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
                    .gap_2()
                    .children(rows),
            )
    }
}

/// The picker's footer, Cancel and Add, which stays in view while the list scrolls.
pub(crate) struct PluginPickerFooter {
    picker: Entity<PluginPicker>,
    controller: WeakEntity<LibrarySessionController>,
    _picker_changed: Subscription,
}

impl PluginPickerFooter {
    pub(crate) fn new(
        picker: Entity<PluginPicker>,
        controller: WeakEntity<LibrarySessionController>,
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
        let label = if picker.moving {
            move_label(count)
        } else {
            add_label(count)
        };
        let add_picker = self.picker.clone();
        let controller = self.controller.clone();
        let cancel = self.controller.clone();
        h_flex()
            .justify_end()
            .gap(px(8.))
            .child(
                app_button("plugin-picker-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(move |_, window, cx| {
                        let _ = cancel.update(cx, |controller, cx| {
                            controller.close_sheet(
                                super::sheet_dialogs::Sheet::PluginPicker,
                                window,
                                cx,
                            );
                        });
                    }),
            )
            .child(
                app_button("plugin-picker-add", ButtonRole::Primary)
                    .label(label)
                    .disabled(count == 0)
                    .on_click(move |_, window, cx| {
                        PluginPickerView::add(&add_picker, &controller, window, cx);
                    }),
            )
    }
}

/// Close and Try again on the queue's summary sheet.
const CLOSE: &str = "Close";
const TRY_AGAIN: &str = "Try again";

/// The one sheet a queue started outside Setup ends with when some plugins couldn't come
/// over: what moved of what was chosen, each failure with its reason, then each plugin that
/// came over. Its [`QueueSummaryFooter`] holds Close and Try again.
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
        let moved = self.summary.moved_lines();
        v_flex()
            .id("queue-summary")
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
            .when(!moved.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("queue-summary-moved")
                        .test_support()
                        .role(Role::Group)
                        .aria_label("Came over")
                        .gap_2()
                        .children(lines("queue-summary-moved-plugin", moved)),
                )
            })
    }
}

/// The summary sheet's footer: Close, Undo replace while Replace replaced some of the person's
/// own, and Try again for only the plugins that failed.
pub(crate) struct QueueSummaryFooter {
    summary: QueueSummary,
    controller: WeakEntity<LibrarySessionController>,
    undo: UndoReplace,
}

impl QueueSummaryFooter {
    pub(crate) const fn new(
        summary: QueueSummary,
        controller: WeakEntity<LibrarySessionController>,
    ) -> Self {
        Self {
            summary,
            controller,
            undo: UndoReplace::Offered,
        }
    }

    /// Undo replace: the person's own that the queue replaced go back (their updates paused).
    /// The footer says so; one that could not is said in a notification and offered again.
    fn undo_replace(
        footer: &WeakEntity<Self>,
        controller: &WeakEntity<LibrarySessionController>,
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
                    if let Err(refused) = result {
                        say_undo_refused(refused, window, cx);
                    }
                    let _ = footer.update(cx, |footer, cx| {
                        footer.undo = undo;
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
        h_flex()
            .justify_end()
            .gap(px(8.))
            .when_some(undo_state, |this, line| {
                let line = SharedString::from(line);
                this.child(muted_line("queue-summary-undo-state", line, cx))
            })
            .when(self.summary.undoable(undo), |this| {
                this.child(
                    app_button("queue-summary-undo-replace", ButtonRole::Neutral)
                        .label(UNDO_REPLACE)
                        .on_click(move |_, window, cx| {
                            Self::undo_replace(&footer, &undo_controller, window, cx);
                        }),
                )
            })
            .child(
                app_button("queue-summary-close", ButtonRole::Neutral)
                    .label(CLOSE)
                    .on_click(move |_, window, cx| {
                        let _ = close.update(cx, |controller, cx| {
                            controller.close_sheet(
                                super::sheet_dialogs::Sheet::QueueSummary,
                                window,
                                cx,
                            );
                        });
                    }),
            )
            .when(!self.summary.failed.is_empty(), |this| {
                this.child(
                    app_button("queue-summary-retry", ButtonRole::Primary)
                        .label(TRY_AGAIN)
                        .accessibility_label(self.summary.retry_label())
                        .on_click(move |_, window, cx| {
                            let _ = retry.update(cx, |controller, cx| {
                                controller.close_sheet(
                                    super::sheet_dialogs::Sheet::QueueSummary,
                                    window,
                                    cx,
                                );
                                controller.retry_plugin_queue(
                                    &summary,
                                    undo,
                                    SummaryPlace::Sheet,
                                    window,
                                    cx,
                                );
                            });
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
            has: vec![HarnessId::ClaudeCode],
            missing: missing.to_vec(),
            ids: vec![(HarnessId::ClaudeCode, format!("{plugin}@acme"))],
            installed_copy: None,
        }
    }

    /// Settings says how many plugins a harness installed, and names a lone one.
    #[test]
    fn the_settings_line_counts_the_plugins_to_move() {
        assert_eq!(
            move_line(&[offer("a", &[]), offer("b", &[HarnessId::Codex])]).as_deref(),
            Some("2 plugins are installed by Claude Code")
        );
        assert_eq!(
            move_line(&[offer("deslop", &[])]).as_deref(),
            Some("deslop is installed by Claude Code")
        );
        assert_eq!(move_line(&[]), None);
        assert_eq!(move_detail(1), "Kitling can give it to all your harnesses.");
        assert_eq!(
            move_detail(2),
            "Kitling can give them to all your harnesses."
        );
    }

    /// Moving says what it does and counts the moves.
    #[gpui::test]
    fn the_move_picker_says_what_moving_does(cx: &mut gpui::TestAppContext) {
        let picker = cx.new(|_| PluginPicker::moving(vec![offer("a", &[])], SummaryPlace::InPlace));
        picker.update(cx, |picker, _| {
            assert_eq!(picker.title(), "Move plugins into Kitling");
            assert_eq!(picker.intro(), MOVE_INTRO);
            assert_eq!(picker.chosen().len(), 1);
        });
        assert_eq!(move_label(1), "Move 1 plugin");
        assert_eq!(move_label(3), "Move 3 plugins");
    }

    /// Everything starts chosen; the title names what was just added.
    #[gpui::test]
    fn the_picker_starts_with_everything_chosen(cx: &mut gpui::TestAppContext) {
        let picker = cx.new(|_| {
            PluginPicker::new(
                vec![
                    offer("a", &[HarnessId::Cursor]),
                    offer("b", &[HarnessId::Cursor]),
                ],
                vec![HarnessId::Cursor],
            )
        });
        picker.update(cx, |picker, cx| {
            assert_eq!(picker.chosen().len(), 2);
            assert_eq!(picker.title(), "Bring your plugins to Cursor?");
            assert_eq!(
                picker.intro(),
                "Each goes to Cursor, after one review of anything to decide."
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

    /// `count` plugins that came over whole.
    fn moved(count: usize) -> Vec<QueueMoved> {
        (0..count)
            .map(|index| QueueMoved {
                plugin: format!("m{index}"),
                whole: true,
            })
            .collect()
    }

    /// A queue's one summary counts what moved of what was chosen and how many couldn't, and
    /// says each failure with its reason; Try again brings over only the failed ones.
    #[test]
    fn the_queue_summary_counts_moves_and_names_each_failure() {
        let summary = QueueSummary {
            moving: true,
            total: 19,
            moved: moved(12),
            failed: (0..7)
                .map(|index| failure(&format!("p{index}"), "Couldn't install. Nothing changed."))
                .collect(),
            ..QueueSummary::default()
        };
        assert_eq!(summary.line(), "Moved 12 of 19 · 7 couldn't move");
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
        assert_eq!(summary.retry_label(), "Try the 7 that couldn't move again");
        let all = QueueSummary {
            moving: true,
            total: 3,
            moved: moved(3),
            ..QueueSummary::default()
        };
        assert_eq!(all.line(), "Moved 3 plugins");
        let one = QueueSummary {
            total: 1,
            moved: moved(1),
            ..all.clone()
        };
        assert_eq!(one.line(), "Moved 1 plugin");
        let closed = QueueSummary {
            total: 3,
            moved: moved(2),
            ..all
        };
        assert_eq!(closed.line(), "Moved 2 of 3");
        let adding = QueueSummary {
            moving: false,
            total: 2,
            moved: moved(1),
            failed: vec![failure("b", "Couldn't find this plugin")],
            ..QueueSummary::default()
        };
        assert_eq!(adding.line(), "Added 1 of 2 · 1 couldn't be added");
        assert_eq!(
            adding.retry_label(),
            "Try the 1 that couldn't be added again"
        );
    }

    /// The summary counts the plugins the person kept their own of and those that came over
    /// only in part, and its details list every plugin that came over.
    #[test]
    fn counts_say_kept_and_partial_moves() {
        let mut came_over = moved(13);
        for moved in came_over.iter_mut().take(3) {
            moved.whole = false;
        }
        let summary = QueueSummary {
            moving: true,
            total: 19,
            moved: came_over,
            kept: 2,
            failed: (0..4)
                .map(|index| failure(&format!("p{index}"), "Couldn't find this plugin"))
                .collect(),
            replaced: Vec::new(),
        };
        assert_eq!(
            summary.line(),
            "Moved 13 of 19 (3 in part) · 2 kept yours · 4 couldn't move"
        );
        assert_eq!(summary.moved_lines()[0], "m0: Moved in part");
        assert_eq!(summary.moved_lines()[12], "m12: Moved");
        let kept = QueueSummary {
            moving: true,
            total: 3,
            moved: moved(2),
            kept: 1,
            ..QueueSummary::default()
        };
        assert_eq!(kept.line(), "Moved 2 of 3 · 1 kept yours");
    }

    fn replaced(name: &str) -> Replaced {
        Replaced {
            resource_id: desktop_app::test_id::<domain::identifiers::ResourceId>(name),
            name: name.to_owned(),
            before: None,
            installed: None,
        }
    }

    /// A summary names the person's own Replace replaced, and in place says where Undo replace
    /// stands; it is offered until they are back.
    #[test]
    fn the_queue_summary_says_what_replace_replaced_and_where_undo_stands() {
        let summary = QueueSummary {
            moving: true,
            total: 3,
            moved: moved(3),
            replaced: vec![replaced("study")],
            ..QueueSummary::default()
        };
        assert_eq!(summary.line(), "Moved 3 plugins · study replaced");
        let cases = [
            (
                UndoReplace::Offered,
                "Moved 3 plugins · study replaced",
                true,
            ),
            (UndoReplace::Undoing, "Putting your study back…", false),
            (
                UndoReplace::Done,
                "Moved 3 plugins · your study is back",
                false,
            ),
            (UndoReplace::Failed, "Couldn't undo the replace.", true),
        ];
        for (undo, line, undoable) in cases {
            assert_eq!(summary.line_after(undo), line, "{undo:?}");
            assert_eq!(summary.undoable(undo), undoable, "{undo:?}");
        }
        let nothing_replaced = QueueSummary {
            replaced: Vec::new(),
            ..summary
        };
        assert!(!nothing_replaced.undoable(UndoReplace::Offered));
        assert_eq!(
            nothing_replaced.line_after(UndoReplace::Done),
            "Moved 3 plugins"
        );
    }
}
