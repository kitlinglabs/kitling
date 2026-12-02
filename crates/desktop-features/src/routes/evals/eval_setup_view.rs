//! Set up evals (E1): the form the Evals page shows until evals are set up. It probes which AI
//! harnesses can run evals and the models each offers (off the foreground), then saves the
//! person's choice with [`preference_writer::set_eval_setup`]. Each harness's model and effort
//! are chosen with [`super::model_picker::ModelPicker`]; its words are [`super::eval_setup`]'s.

use std::collections::BTreeMap;
use std::rc::Rc;

use desktop_app::eval_harnesses::EvalHarnesses;
use desktop_app::preference_writer;
use desktop_app::supervisor::LibraryRequestHandle;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::{Tone, busy_line, status_line};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, IntoElement, Render, Role,
    SharedString, Subscription, Task, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _,
    button::ButtonVariants as _,
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    skeleton::Skeleton,
    v_flex,
};

use super::eval_setup::{
    self as copy, HarnessRow, ModelPick, ModelSlot, SetupForm, SetupMode, SetupPage, SetupProblem,
    model_menu_label, other_model_label,
};
use super::model_picker::{ModelCatalog, ModelPicker, ModelValue};
use crate::features::harness_icons::icon;
use crate::routes::settings::settings_view::{
    settings_panel, settings_panel_with_action, settings_row_with_leading,
};
use domain::harness::HarnessId;
use runtime::harness_catalog::display_name;
use runtime::preferences::eval_setup::EvalSetup;

/// The form's widest extent.
const SETUP_WIDTH: f32 = 560.;
/// How far back Usage's models and most used harness are read.
pub(super) const USAGE_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// What Set up evals tells the Evals page, or Settings › Evals.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EvalSetupEvent {
    /// Save and continue saved the setup: evals are set up.
    Saved,
    /// In Settings, a harness, model or drafting model changed: the page saves what the form
    /// now makes.
    Changed,
}

pub(crate) struct EvalSetupView {
    request_handle: Option<LibraryRequestHandle>,
    mode: SetupMode,
    pub(super) page: SetupPage,
    /// The typed model ID per slot whose menu holds Other model ID…, made when it is chosen.
    typed: BTreeMap<ModelSlot, (Entity<InputState>, Subscription)>,
    /// The person changed the form since it showed: a probe that lands keeps their choices.
    touched: bool,
    /// Refresh (or Check again) is probing: its button waits.
    refreshing: bool,
    load: Option<Task<()>>,
}

impl EventEmitter<EvalSetupEvent> for EvalSetupView {}

impl EvalSetupView {
    /// The form in `mode`; in Settings it starts from the saved setup. It shows at once from
    /// the harnesses last probed, or in Settings from the saved setup, and probes again only
    /// once that answer is stale; only a first probe with nothing to show waits, on a
    /// placeholder shaped like the form.
    pub(crate) fn new(
        request_handle: Option<LibraryRequestHandle>,
        mode: SetupMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            request_handle,
            mode,
            page: SetupPage::Checking,
            typed: BTreeMap::new(),
            touched: false,
            refreshing: false,
            load: None,
        };
        view.start(cx);
        view
    }

    /// Settings › Evals shown again: the form starts over from the saved setup, as it did when
    /// built, with the Library's request handle as it is now.
    pub(crate) fn reload_saved(
        &mut self,
        request_handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        self.request_handle = request_handle;
        self.page = SetupPage::Checking;
        self.typed.clear();
        self.touched = false;
        self.refreshing = false;
        self.start(cx);
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if let Some(harnesses) = EvalHarnesses::cached(cx) {
            self.page = self.page_of(&harnesses, None, cx);
        } else if self.mode == SetupMode::Settings
            && let (Some(setup), _) = preference_writer::current_eval_setup(cx)
        {
            self.page = SetupPage::saved(&setup);
        }
        self.load(false, cx);
    }

    /// Check again: looks for the harnesses from scratch.
    pub(super) fn check(&mut self, cx: &mut Context<Self>) {
        self.load(true, cx);
    }

    /// Refresh in the harness group's header: probes the harnesses and their models again,
    /// keeping the form as it is until the answer lands.
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.refreshing {
            self.load(true, cx);
        }
    }

    /// The page for `harnesses` as probed, with the harness Usage saw used most: in Settings
    /// as saved, else as the person left the form.
    fn page_of(
        &self,
        harnesses: &[runtime::evals::EvalHarness],
        most_used: Option<HarnessId>,
        cx: &App,
    ) -> SetupPage {
        let mut page = SetupPage::of(harnesses, most_used);
        if let SetupPage::Form(form) = &mut page {
            match &self.page {
                SetupPage::Form(before) if self.touched => form.carry_over(before),
                _ => {
                    if self.mode == SetupMode::Settings
                        && let (Some(setup), _) = preference_writer::current_eval_setup(cx)
                    {
                        form.seed(&setup);
                    }
                }
            }
        }
        page
    }

    /// Probes the harnesses and their models (on a thread of their own; the kept answer while
    /// it is fresh, unless `refresh`) and reads the harness Usage saw used most, then shows
    /// the form. What shows meanwhile stays.
    fn load(&mut self, refresh: bool, cx: &mut Context<Self>) {
        self.refreshing = refresh;
        let probe = if refresh {
            EvalHarnesses::refresh(cx)
        } else {
            EvalHarnesses::probe(cx)
        };
        // The form already showing keeps its ticks: the harness used most only picks the
        // first one shown.
        let most_used = matches!(self.page, SetupPage::Checking | SetupPage::NoHarness)
            .then(|| {
                self.request_handle.as_ref().map(|handle| {
                    let since =
                        crate::features::relative_time::now_ms(cx).saturating_sub(USAGE_WINDOW_MS);
                    handle.read_most_used_harness(since, cx)
                })
            })
            .flatten();
        self.load = Some(cx.spawn(async move |this, cx| {
            let harnesses = probe.await;
            let most_used = match most_used {
                Some(read) => read.await.unwrap_or_else(|error| {
                    tracing::warn!(%error, "Set up evals couldn't read the harness used most");
                    None
                }),
                None => None,
            };
            let _ = this.update(cx, |view, cx| {
                view.refreshing = false;
                let page = view.page_of(&harnesses, most_used, cx);
                if page != view.page {
                    // A typed model ID whose row is gone has nothing left to type into.
                    let listed = |slot: &ModelSlot| match (slot, &page) {
                        (ModelSlot::Harness(harness), SetupPage::Form(form)) => {
                            form.rows.iter().any(|row| row.harness == *harness)
                        }
                        (ModelSlot::Drafting, SetupPage::Form(_)) => true,
                        _ => false,
                    };
                    view.typed.retain(|slot, _| listed(slot));
                    view.page = page;
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    const fn form_mut(&mut self) -> Option<&mut SetupForm> {
        match &mut self.page {
            SetupPage::Form(form) => Some(form),
            SetupPage::Checking | SetupPage::NoHarness => None,
        }
    }

    pub(crate) fn toggle(
        &mut self,
        harness: domain::harness::HarnessId,
        ticked: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = self.form_mut() {
            form.toggle(harness, ticked);
            self.touched = true;
            self.changed(cx);
            cx.notify();
        }
    }

    /// Sets what `slot`'s picker holds; Other model ID… shows a field to type it in, focused.
    pub(crate) fn pick(
        &mut self,
        slot: ModelSlot,
        value: ModelValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if value.pick == ModelPick::Other {
            let field = self.typed_field(slot, window, cx);
            field.update(cx, |field, cx| field.focus(window, cx));
        }
        if let Some(form) = self.form_mut() {
            form.pick(slot, value);
            self.touched = true;
            self.changed(cx);
            cx.notify();
        }
    }

    fn typed_field(
        &mut self,
        slot: ModelSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some((field, _)) = self.typed.get(&slot) {
            return field.clone();
        }
        let field =
            cx.new(|cx| InputState::new(window, cx).placeholder(copy::OTHER_MODEL_PLACEHOLDER));
        let changed = cx.subscribe(&field, |view, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                view.touched = true;
                view.changed(cx);
                cx.notify();
            }
        });
        self.typed.insert(slot, (field.clone(), changed));
        field
    }

    /// The model ID typed for `slot`.
    fn typed(&self, slot: ModelSlot, cx: &App) -> String {
        self.typed
            .get(&slot)
            .map_or_default(|(field, _)| field.read(cx).value().to_string())
    }

    /// In Settings, an edit shows the form's problems from then on and tells the page.
    fn changed(&mut self, cx: &mut Context<Self>) {
        if self.mode == SetupMode::Settings {
            self.show_problems();
            cx.emit(EvalSetupEvent::Changed);
        }
    }

    /// Shows what stops the form making a setup, under where it is fixed.
    pub(crate) const fn show_problems(&mut self) {
        if let Some(form) = self.form_mut() {
            form.attempted = true;
        }
    }

    /// The setup the form makes now: its harnesses, their models and the drafting model;
    /// `None` while it is checking or has a problem.
    pub(crate) fn chosen(&self, cx: &App) -> Option<EvalSetup> {
        let SetupPage::Form(form) = &self.page else {
            return None;
        };
        form.setup(&|slot| self.typed(slot, cx)).ok()
    }

    /// The harnesses the form lists: those installed that can run evals.
    pub(crate) fn listed(&self) -> Vec<domain::harness::HarnessId> {
        match &self.page {
            SetupPage::Form(form) => form.rows.iter().map(|row| row.harness).collect(),
            SetupPage::Checking | SetupPage::NoHarness => Vec::new(),
        }
    }

    /// Save and continue: saves the setup, or shows what stops it under where it is fixed.
    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        let SetupPage::Form(form) = &self.page else {
            return;
        };
        let saved = form.setup(&|slot| self.typed(slot, cx));
        match saved {
            Ok(setup) => {
                preference_writer::set_eval_setup(setup, cx).detach();
                cx.emit(EvalSetupEvent::Saved);
            }
            Err(_) => {
                if let Some(form) = self.form_mut() {
                    form.attempted = true;
                }
            }
        }
        cx.notify();
    }

    fn render_form(&self, form: &SetupForm, cx: &Context<Self>) -> AnyElement {
        let typed = |slot: ModelSlot| self.typed(slot, cx);
        let problems = form.shown_problems(&typed);
        let problem_for = |slot: Option<ModelSlot>| {
            problems
                .iter()
                .find(|problem| problem.slot() == slot)
                .map(SetupProblem::message)
        };
        let view = cx.weak_entity();
        let harnesses_title = match self.mode {
            SetupMode::Gate => copy::HARNESSES,
            SetupMode::Settings => copy::NEW_EVALS_RUN_ON,
        };
        let refresh = app_button("eval-setup-refresh", ButtonRole::Neutral)
            .label(if self.refreshing {
                copy::CHECKING
            } else {
                copy::REFRESH
            })
            .icon(IconName::Redo)
            .ghost()
            .small()
            .loading(self.refreshing)
            .disabled(self.refreshing)
            .accessibility_label(copy::REFRESH_LABEL)
            .on_click(cx.listener(|view, _, _, cx| view.refresh(cx)));
        let harnesses = settings_panel_with_action(harnesses_title, refresh)
            .children(form.rows.iter().map(|row| {
                self.render_harness_row(
                    row,
                    problem_for(Some(ModelSlot::Harness(row.harness))),
                    &view,
                    cx,
                )
            }))
            .when_some(problem_for(None), |this, message| {
                this.child(problem_line("eval-setup-problem-harnesses", message, cx))
            });
        let drafting =
            settings_panel(copy::DRAFTING, None).child(form.drafting_menu.as_ref().map_or_else(
                || {
                    div()
                        .id("eval-setup-no-claude-code")
                        .test_support()
                        .px_1()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(copy::NO_CLAUDE_CODE)
                        .into_any_element()
                },
                |menu| {
                    let change = |label: String| {
                        drafting_button(label.into(), self.mode, menu, &form.drafting, &view)
                    };
                    let row = match self.mode {
                        SetupMode::Gate => drafting_row(
                            form.drafting_line(&typed).into(),
                            change(copy::CHANGE.to_owned()),
                            cx,
                        ),
                        SetupMode::Settings => settings_row_with_leading(
                            "eval-setup-drafting",
                            display_name(HarnessId::ClaudeCode),
                            Some(copy::DRAFTING_DETAIL.into()),
                            icon(HarnessId::ClaudeCode, cx.theme().mode.is_dark()),
                            change(form.drafting_label()),
                            cx,
                        )
                        .into_any_element(),
                    };
                    v_flex()
                        .gap_2()
                        .child(row)
                        .children(self.render_typed(ModelSlot::Drafting, &form.drafting))
                        .when_some(problem_for(Some(ModelSlot::Drafting)), |this, message| {
                            this.child(problem_line("eval-setup-problem-drafting", message, cx))
                        })
                        .into_any_element()
                },
            ));
        v_flex()
            .gap_6()
            .child(harnesses)
            .child(drafting)
            .when(self.mode == SetupMode::Gate, |this| {
                this.child(
                    h_flex().justify_end().child(
                        app_button("eval-setup-save", ButtonRole::Primary)
                            .label(copy::SAVE)
                            .on_click(cx.listener(|view, _, _, cx| view.save(cx))),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_harness_row(
        &self,
        row: &HarnessRow,
        problem: Option<String>,
        view: &WeakEntity<Self>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let harness = row.harness;
        let slot = ModelSlot::Harness(harness);
        let checkbox = {
            let view = view.clone();
            Checkbox::new(SharedString::from(format!(
                "eval-setup-tick-{}",
                harness.wire_value()
            )))
            .accessibility_label(row.name)
            .checked(row.ticked)
            .on_click(move |ticked, _, cx| {
                let _ = view.update(cx, |view, cx| view.toggle(harness, *ticked, cx));
            })
        };
        let leading = h_flex()
            .gap_3()
            .items_center()
            .child(checkbox)
            .child(icon(harness, cx.theme().mode.is_dark()));
        // An unticked harness shows no model picker: nothing on the row acts until it's ticked.
        let trailing = if row.ticked {
            let view = view.clone();
            ModelPicker::new(
                SharedString::from(format!("eval-setup-model-{}", harness.wire_value())),
                harness,
                row.catalog.clone(),
                row.value(),
                Rc::new(move |value, window, cx| {
                    let _ = view.update(cx, |view, cx| view.pick(slot, value, window, cx));
                }),
            )
            .into_any_element()
        } else {
            div().into_any_element()
        };
        v_flex()
            .gap_2()
            .child(settings_row_with_leading(
                SharedString::from(format!("eval-setup-harness-{}", harness.wire_value())),
                row.name,
                // A saved setup shows before its harnesses are probed, without versions.
                (!row.version.is_empty()).then(|| row.version.clone().into()),
                leading,
                trailing,
                cx,
            ))
            .when(row.ticked, |this| {
                this.children(self.render_typed(slot, &row.model))
            })
            .when_some(problem.filter(|_| row.ticked), |this, message| {
                this.child(problem_line(
                    SharedString::from(format!("eval-setup-problem-{}", harness.wire_value())),
                    message,
                    cx,
                ))
            })
            .into_any_element()
    }

    /// The field Other model ID… types into, while `pick` holds it.
    fn render_typed(&self, slot: ModelSlot, pick: &ModelPick) -> Option<AnyElement> {
        if *pick != ModelPick::Other {
            return None;
        }
        let (field, _) = self.typed.get(&slot)?;
        Some(
            div()
                .pl(px(28.))
                .child(
                    Input::new(field)
                        .small()
                        .aria_label(other_model_label(slot)),
                )
                .into_any_element(),
        )
    }

    /// A first probe with nothing to show yet: both groups as placeholders shaped like the
    /// form, so what follows the form doesn't move when the harnesses land.
    fn render_checking(&self, cx: &Context<Self>) -> AnyElement {
        let harnesses_title = match self.mode {
            SetupMode::Gate => copy::HARNESSES,
            SetupMode::Settings => copy::NEW_EVALS_RUN_ON,
        };
        let placeholder = |count: usize| {
            v_flex()
                .gap_2()
                .children((0..count).map(|_| Skeleton::new().h(px(40.))))
        };
        v_flex()
            .id("eval-setup-checking")
            .test_support()
            .role(Role::Status)
            .aria_label(copy::CHECKING)
            .gap_6()
            .child(
                settings_panel(harnesses_title, None)
                    .child(busy_line("eval-setup-checking-line", copy::CHECKING, cx))
                    .child(placeholder(2)),
            )
            .child(settings_panel(copy::DRAFTING, None).child(placeholder(1)))
            .into_any_element()
    }

    fn render_body(&self, cx: &Context<Self>) -> AnyElement {
        match &self.page {
            SetupPage::Checking => self.render_checking(cx),
            SetupPage::NoHarness => v_flex()
                .id("eval-setup-no-harness")
                .test_support()
                .role(Role::Status)
                .aria_label(copy::NO_HARNESS)
                .gap_3()
                .items_start()
                .child(div().child(copy::NO_HARNESS))
                .child(
                    app_button("eval-setup-check-again", ButtonRole::Neutral)
                        .label(copy::CHECK_AGAIN)
                        .icon(IconName::Redo)
                        .on_click(cx.listener(|view, _, _, cx| view.check(cx))),
                )
                .into_any_element(),
            SetupPage::Form(form) => self.render_form(form, cx),
        }
    }
}

/// Drafting and judging's row: who drafts on which model over what it does, and Change.
fn drafting_row(line: SharedString, change: impl IntoElement, cx: &App) -> AnyElement {
    h_flex()
        .id("eval-setup-drafting")
        .test_support()
        .role(Role::Group)
        .aria_label(line.clone())
        .aria_description(copy::DRAFTING_DETAIL)
        .w_full()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().child(line))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(copy::DRAFTING_DETAIL),
                ),
        )
        .child(div().flex_none().child(change))
        .into_any_element()
}

/// An error under the control it is about, with an icon so it never reads by colour alone.
fn problem_line(id: impl Into<gpui::ElementId>, message: String, cx: &App) -> AnyElement {
    div()
        .px_1()
        .child(status_line(
            id,
            message,
            Tone::Error,
            IconName::TriangleAlert,
            cx,
        ))
        .into_any_element()
}

/// Drafting and judging's button, which opens its model menu: Change beside the drafting line,
/// or in Settings the model's name with a caret. It takes no effort, so it keeps a plain menu:
/// Claude Code's models by name, and Other model ID…, the one it holds checked.
fn drafting_button(
    label: SharedString,
    mode: SetupMode,
    catalog: &ModelCatalog,
    current: &ModelPick,
    view: &WeakEntity<EvalSetupView>,
) -> impl IntoElement {
    let (catalog, current, view) = (catalog.clone(), current.clone(), view.clone());
    let on_pick = Rc::new(move |pick: ModelPick, window: &mut Window, cx: &mut App| {
        let value = ModelValue { pick, effort: None };
        let _ = view.update(cx, |view, cx| {
            view.pick(ModelSlot::Drafting, value, window, cx);
        });
    });
    app_button("eval-setup-drafting-change", ButtonRole::Neutral)
        .label(label)
        .outline()
        .dropdown_caret(mode == SetupMode::Settings)
        .accessibility_label(model_menu_label(ModelSlot::Drafting))
        .dropdown_menu(move |popup, _, _| {
            let item = |popup: PopupMenu, label: &str, pick: ModelPick| {
                let on_pick = Rc::clone(&on_pick);
                let checked = current == pick;
                popup.item(
                    PopupMenuItem::new(label.to_owned())
                        .checked(checked)
                        .on_click(move |_, window, cx| on_pick(pick.clone(), window, cx)),
                )
            };
            let popup = catalog.models.iter().fold(popup, |popup, model| {
                item(popup, &model.name, ModelPick::Chosen(model.id.clone()))
            });
            let popup = if catalog.models.is_empty() {
                popup
            } else {
                popup.separator()
            };
            item(popup, copy::OTHER_MODEL, ModelPick::Other)
        })
}

impl Render for EvalSetupView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // In Settings the page draws the title; the form is its first groups.
        if self.mode == SetupMode::Settings {
            return div()
                .id("eval-setup")
                .test_support()
                .w_full()
                .child(self.render_body(cx))
                .into_any_element();
        }
        div()
            .id("eval-setup-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .id("eval-setup")
                    .test_support()
                    .role(Role::Region)
                    .aria_label(copy::TITLE)
                    .w_full()
                    .max_w(px(SETUP_WIDTH))
                    .mx_auto()
                    .px_4()
                    .py(px(64.))
                    .gap_6()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                heading("eval-setup-title", copy::TITLE, 1)
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(copy::DESCRIPTION),
                            ),
                    )
                    .child(self.render_body(cx)),
            )
            .into_any_element()
    }
}
