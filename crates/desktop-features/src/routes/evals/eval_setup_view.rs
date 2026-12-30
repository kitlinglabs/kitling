//! Set up evals: the form the Evals page shows until evals are set up. It probes which AI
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
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::{Tone, busy_line, muted_line, status_line};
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
    menu::{DropdownMenu as _, PopupMenuItem},
    skeleton::Skeleton,
    v_flex,
};

use super::eval_setup::{
    self as copy, HarnessRow, ModelPick, ModelSlot, SetupForm, SetupMode, SetupPage, SetupProblem,
    other_model_label,
};
use super::model_picker::{ModelPicker, ModelValue};
use crate::features::harness_icons::icon;
use crate::features::settings_layout::settings_panel;
use domain::harness::HarnessId;
use runtime::harness_catalog::display_name;
use runtime::preferences::eval_setup::EvalSetup;

const SETUP_WIDTH: f32 = 560.;
pub(super) const USAGE_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EvalSetupEvent {
    Saved,
    Changed,
}

/// Names the harnesses that are turned on but have no row, so none looks forgotten.
fn cannot_run_line(cx: &App) -> Option<String> {
    let without = preference_writer::turned_on_harnesses(cx)
        .into_iter()
        .filter(|harness| {
            !runtime::evals::environment::headless_harnesses().any(|runs| runs == *harness)
        })
        .map(display_name)
        .collect::<Vec<_>>();
    (!without.is_empty()).then(|| {
        format!(
            "Evals can’t run in {} yet.",
            crate::presenters::join_names(&without)
        )
    })
}

pub(crate) struct EvalSetupView {
    request_handle: Option<LibraryRequestHandle>,
    mode: SetupMode,
    pub(super) page: SetupPage,
    typed: BTreeMap<ModelSlot, (Entity<InputState>, Subscription)>,
    touched: bool,
    refreshing: bool,
    load: Option<Task<()>>,
}

impl EventEmitter<EvalSetupEvent> for EvalSetupView {}

impl EvalSetupView {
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
            let turned_on = preference_writer::turned_on_harnesses(cx);
            self.page = SetupPage::saved(&setup.limited_to(|harness| turned_on.contains(&harness)));
        }
        self.load(false, cx);
    }

    pub(super) fn check(&mut self, cx: &mut Context<Self>) {
        self.load(true, cx);
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.refreshing {
            self.load(true, cx);
        }
    }

    fn page_of(
        &self,
        harnesses: &[runtime::evals::environment::EvalHarness],
        most_used: Option<HarnessId>,
        cx: &App,
    ) -> SetupPage {
        // Only a harness that is turned on is offered: one installed but off is not.
        let turned_on = preference_writer::turned_on_harnesses(cx);
        let harnesses: Vec<runtime::evals::environment::EvalHarness> = harnesses
            .iter()
            .filter(|harness| turned_on.contains(&harness.harness))
            .cloned()
            .collect();
        let mut page = SetupPage::of(&harnesses, most_used);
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

    pub(crate) fn pick_drafting_harness(
        &mut self,
        harness: domain::harness::HarnessId,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = self.form_mut() {
            form.pick_drafting_harness(harness);
            self.touched = true;
            self.changed(cx);
            cx.notify();
        }
    }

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

    fn typed(&self, slot: ModelSlot, cx: &App) -> String {
        self.typed
            .get(&slot)
            .map_or_default(|(field, _)| field.read(cx).value().to_string())
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        if self.mode == SetupMode::Settings {
            self.show_problems();
            cx.emit(EvalSetupEvent::Changed);
        }
    }

    pub(crate) const fn show_problems(&mut self) {
        if let Some(form) = self.form_mut() {
            form.attempted = true;
        }
    }

    pub(crate) fn chosen(&self, cx: &App) -> Option<EvalSetup> {
        let SetupPage::Form(form) = &self.page else {
            return None;
        };
        form.setup(&|slot| self.typed(slot, cx)).ok()
    }

    pub(crate) fn listed(&self) -> Vec<domain::harness::HarnessId> {
        match &self.page {
            SetupPage::Form(form) => form.rows.iter().map(|row| row.harness).collect(),
            SetupPage::Checking | SetupPage::NoHarness => Vec::new(),
        }
    }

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
        let harnesses = settings_panel(harnesses_title)
            .action(refresh)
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
            })
            .when_some(cannot_run_line(cx), |this, line| {
                this.child(muted_line("eval-setup-cannot-run", line, cx).px_4().py_3())
            });
        let drafting = form.has_ticked_harness().then(|| {
            self.render_drafting_panel(
                form,
                problem_for(Some(ModelSlot::Drafting)),
                &typed,
                &view,
                cx,
            )
        });
        v_flex()
            .gap_6()
            .child(harnesses)
            .children(drafting)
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

    fn render_drafting_panel(
        &self,
        form: &SetupForm,
        problem: Option<String>,
        typed: &impl Fn(ModelSlot) -> String,
        view: &WeakEntity<Self>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let eligible = form.helper_harnesses();
        let body = form.drafting_row().map_or_else(
            || {
                let message = if form.has_ticked_harness() {
                    copy::NO_HELPER_HARNESS
                } else {
                    copy::NO_ENABLED_HARNESS
                };
                div()
                    .id("eval-setup-no-claude-code")
                    .test_support()
                    .px_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message)
                    .into_any_element()
            },
            |row| {
                let harness = row.harness;
                let picker_view = view.clone();
                let model_picker = ModelPicker::new(
                    "eval-setup-drafting-change",
                    harness,
                    row.catalog.clone(),
                    form.drafting_value(),
                    Rc::new(move |value, window, cx| {
                        let _ = picker_view.update(cx, |view, cx| {
                            view.pick(ModelSlot::Drafting, value, window, cx);
                        });
                    }),
                )
                .slot(ModelSlot::Drafting);
                let controls = if eligible.len() > 1 {
                    let options: Vec<(HarnessId, &'static str)> =
                        eligible.iter().map(|r| (r.harness, r.name)).collect();
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(drafting_harness_button(harness, options, view))
                        .child(model_picker)
                        .into_any_element()
                } else {
                    model_picker.into_any_element()
                };
                let row_el = match self.mode {
                    SetupMode::Gate => {
                        SettingRow::new("eval-setup-drafting", form.drafting_line(typed))
                            .wide_description(true)
                    }
                    SetupMode::Settings => {
                        SettingRow::new("eval-setup-drafting", display_name(harness))
                            .leading(icon(harness, cx.theme().mode.is_dark()))
                    }
                }
                .described(copy::DRAFTING_DETAIL)
                .field(controls);
                v_flex()
                    .gap_2()
                    .child(row_el)
                    .children(self.render_typed(ModelSlot::Drafting, &form.drafting))
                    .when_some(problem, |this, message| {
                        this.child(problem_line("eval-setup-problem-drafting", message, cx))
                    })
                    .into_any_element()
            },
        );
        settings_panel(copy::DRAFTING)
            .child(body)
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
            .child(
                SettingRow::new(
                    SharedString::from(format!("eval-setup-harness-{}", harness.wire_value())),
                    row.name,
                )
                .leading(leading)
                // A saved setup shows before its harnesses are probed, without versions.
                .when(!row.version.is_empty(), |this| {
                    this.described(row.version.clone())
                })
                .field(trailing),
            )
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
                settings_panel(harnesses_title)
                    .child(busy_line("eval-setup-checking-line", copy::CHECKING, cx))
                    .child(placeholder(2)),
            )
            .child(settings_panel(copy::DRAFTING).child(placeholder(1)))
            .into_any_element()
    }

    fn render_body(&self, cx: &Context<Self>) -> AnyElement {
        match &self.page {
            SetupPage::Checking => self.render_checking(cx),
            SetupPage::NoHarness => v_flex()
                .id("eval-setup-no-harness")
                .test_support()
                .role(Role::Status)
                .aria_label(copy::no_harness())
                .gap_3()
                .items_start()
                .child(div().child(copy::no_harness()))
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

/// Harness selector shown beside the drafting model picker when 2+ enabled harnesses support
/// drafting and judging.
fn drafting_harness_button(
    current: HarnessId,
    options: Vec<(HarnessId, &'static str)>,
    view: &WeakEntity<EvalSetupView>,
) -> impl IntoElement {
    let view = view.clone();
    let label = display_name(current);
    app_button("eval-setup-drafting-harness", ButtonRole::Neutral)
        .label(label)
        .outline()
        .dropdown_caret(true)
        .accessibility_label(format!("{label}, {}", copy::DRAFTING_HARNESS_LABEL))
        .dropdown_menu(move |popup, _, _| {
            options.iter().fold(popup, |popup, (harness, name)| {
                let harness = *harness;
                let view = view.clone();
                popup.item(
                    PopupMenuItem::new(*name)
                        .checked(harness == current)
                        .on_click(move |_, _, cx| {
                            let _ =
                                view.update(cx, |view, cx| view.pick_drafting_harness(harness, cx));
                        }),
                )
            })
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
                v_flex().w_full().items_center().child(
                    v_flex()
                        .id("eval-setup")
                        .test_support()
                        .role(Role::Region)
                        .aria_label(copy::TITLE)
                        .w_full()
                        .max_w(px(SETUP_WIDTH))
                        .px(px(desktop_ui::tokens::PAGE_GUTTER))
                        .py(px(64.))
                        .gap_6()
                        .child(
                            v_flex()
                                .gap_2()
                                .child(
                                    heading("eval-setup-title", copy::TITLE, 2)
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
                ),
            )
            .into_any_element()
    }
}
