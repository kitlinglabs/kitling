//! The model picker: one button per harness,
//! labelled with the model and effort it holds ("Opus 5.5 (High)"), that opens a popover with a
//! search field over the harness's own models (each its name over its description, the current
//! one checked), Other model ID…, and the reasoning efforts the chosen model takes.
//!
//! Set up evals, Settings › Evals, the eval sheet's "This eval runs on" and the Run popover's
//! Run in rows all choose a harness's model and effort through it. Drafting and judging keeps
//! its plain model menu: it takes no effort.

use std::collections::BTreeMap;
use std::rc::Rc;

use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::controls::choice;
use domain::eval_suite::EvalEffort;
use domain::harness::HarnessId;
use gpui::{
    Anchor, AnyElement, App, Axis, FontWeight, IntoElement, RenderOnce, SharedString, Window, div,
    prelude::*, px,
};
use gpui_base::{IndexPath, RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Sizable,
    command::{Command, CommandItem, CommandState},
    popover::Popover,
    v_flex,
};
use runtime::evals::EvalHarness;
use runtime::harness_catalog::display_name;

use super::eval_setup::{CHOOSE_MODEL, ModelPick, ModelSlot, OTHER_MODEL, model_menu_label};

pub(crate) const EFFORT: &str = "Effort";
pub(crate) const DEFAULT_EFFORT: &str = "Default";
pub(crate) const NO_MATCHING_MODEL: &str = "No model matches.";

const PICKER_WIDTH: f32 = 400.;
const LIST_MAX_HEIGHT: f32 = 300.;

#[must_use]
pub(crate) fn search_placeholder(harness: HarnessId) -> String {
    format!("Search {} models", display_name(harness))
}

#[must_use]
pub(crate) fn effort_label(harness: HarnessId) -> String {
    format!("{EFFORT} for {}", display_name(harness))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PickerModel {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) efforts: Vec<EvalEffort>,
}

/// A harness's models as the picker lists them: its own catalog in its order, then any model
/// chosen before that the catalog doesn't list; and the efforts a model it doesn't describe
/// (or a typed model ID) takes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ModelCatalog {
    pub(crate) models: Vec<PickerModel>,
    levels: Vec<EvalEffort>,
}

impl ModelCatalog {
    #[must_use]
    pub(crate) fn of(harness: &EvalHarness) -> Self {
        Self {
            models: harness
                .models
                .iter()
                .map(|model| PickerModel {
                    id: model.id.clone(),
                    name: model.name.clone(),
                    description: model.description.clone(),
                    efforts: harness.efforts_for(&model.id),
                })
                .collect(),
            levels: if harness.takes_effort() {
                harness.effort_levels()
            } else {
                Vec::new()
            },
        }
    }

    /// Lists `model` last when the catalog doesn't list it yet, so the picker can check it.
    pub(crate) fn offer(&mut self, model: &str) {
        if !self.models.iter().any(|known| known.id == model) {
            self.models.push(PickerModel {
                id: model.to_owned(),
                name: model.to_owned(),
                description: String::new(),
                efforts: self.levels.clone(),
            });
        }
    }

    #[must_use]
    pub(crate) fn name<'a>(&'a self, model: &'a str) -> &'a str {
        self.models
            .iter()
            .find(|known| known.id == model)
            .map_or(model, |known| known.name.as_str())
    }

    #[must_use]
    pub(crate) fn efforts(&self, pick: &ModelPick) -> &[EvalEffort] {
        match pick {
            ModelPick::Chosen(model) => self
                .models
                .iter()
                .find(|known| known.id == *model)
                .map_or(self.levels.as_slice(), |known| known.efforts.as_slice()),
            ModelPick::Other | ModelPick::Unchosen => &self.levels,
        }
    }

    #[must_use]
    pub(crate) fn with_model(&self, value: &ModelValue, pick: ModelPick) -> ModelValue {
        let effort = value
            .effort
            .clone()
            .filter(|effort| self.efforts(&pick).contains(effort));
        ModelValue { pick, effort }
    }

    #[must_use]
    pub(crate) fn matching(&self, query: &str) -> Vec<&PickerModel> {
        let query = query.trim().to_lowercase();
        self.models
            .iter()
            .filter(|model| {
                query.is_empty()
                    || [&model.name, &model.id, &model.description]
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query))
            })
            .collect()
    }

    /// The button's label: "Opus 5.5 (High)", "Opus 5.5" at Default, the id of a model the
    /// harness doesn't name, Other model ID…, or Choose a model.
    #[must_use]
    pub(crate) fn label(&self, value: &ModelValue) -> String {
        let model = match &value.pick {
            ModelPick::Chosen(model) => self.name(model),
            ModelPick::Other => OTHER_MODEL,
            ModelPick::Unchosen => CHOOSE_MODEL,
        };
        with_effort(model, value.effort.as_ref())
    }
}

pub(crate) fn with_effort(model: &str, effort: Option<&EvalEffort>) -> String {
    effort.map_or_else(
        || model.to_owned(),
        |effort| format!("{model} ({})", effort.label()),
    )
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ModelValue {
    pub(crate) pick: ModelPick,
    pub(crate) effort: Option<EvalEffort>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ModelCatalogs(BTreeMap<HarnessId, ModelCatalog>);

impl ModelCatalogs {
    #[must_use]
    pub(crate) fn of(probed: &[EvalHarness]) -> Self {
        Self(
            probed
                .iter()
                .map(|harness| (harness.harness, ModelCatalog::of(harness)))
                .collect(),
        )
    }

    #[must_use]
    pub(crate) fn catalog(&self, harness: HarnessId) -> ModelCatalog {
        self.0.get(&harness).cloned().unwrap_or_default()
    }

    /// `harness`'s name for `model`: "Opus 5.5"; the id when its catalog doesn't list it.
    #[must_use]
    pub(crate) fn name<'a>(&'a self, harness: HarnessId, model: &'a str) -> &'a str {
        self.0
            .get(&harness)
            .map_or(model, |catalog| catalog.name(model))
    }

    #[must_use]
    pub(crate) fn choice(
        &self,
        harness: HarnessId,
        model: Option<&str>,
        effort: Option<&EvalEffort>,
    ) -> Option<String> {
        match (model, effort) {
            (Some(model), effort) => Some(with_effort(self.name(harness, model), effort)),
            (None, Some(effort)) => Some(format!("{} effort", effort.label())),
            (None, None) => None,
        }
    }
}

pub(crate) type OnModelChange = Rc<dyn Fn(ModelValue, &mut Window, &mut App)>;
pub(crate) type OnPickerOpen = Rc<dyn Fn(bool, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub(crate) struct ModelPicker {
    id: SharedString,
    harness: HarnessId,
    /// What the picker chooses, which names it: a harness's model unless set otherwise.
    slot: ModelSlot,
    catalog: ModelCatalog,
    value: ModelValue,
    label: SharedString,
    offers_other: bool,
    anchor: Anchor,
    small: bool,
    on_change: OnModelChange,
    on_open_change: Option<OnPickerOpen>,
}

impl ModelPicker {
    pub(crate) fn new(
        id: impl Into<SharedString>,
        harness: HarnessId,
        catalog: ModelCatalog,
        value: ModelValue,
        on_change: OnModelChange,
    ) -> Self {
        let label = catalog.label(&value).into();
        Self {
            id: id.into(),
            harness,
            slot: ModelSlot::Harness(harness),
            catalog,
            value,
            label,
            offers_other: true,
            anchor: Anchor::TopRight,
            small: false,
            on_change,
            on_open_change: None,
        }
    }

    #[must_use]
    pub(crate) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }

    /// Chooses for `slot` rather than for its harness's runs, and is named for it.
    #[must_use]
    pub(crate) const fn slot(mut self, slot: ModelSlot) -> Self {
        self.slot = slot;
        self
    }

    #[must_use]
    pub(crate) const fn without_other(mut self) -> Self {
        self.offers_other = false;
        self
    }

    #[must_use]
    pub(crate) const fn anchor(mut self, anchor: Anchor) -> Self {
        self.anchor = anchor;
        self
    }

    #[must_use]
    pub(crate) const fn small(mut self) -> Self {
        self.small = true;
        self
    }

    #[must_use]
    pub(crate) fn on_open_change(mut self, on_open_change: OnPickerOpen) -> Self {
        self.on_open_change = Some(on_open_change);
        self
    }
}

impl RenderOnce for ModelPicker {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            id,
            harness,
            slot,
            catalog,
            value,
            label,
            offers_other,
            anchor,
            small,
            on_change,
            on_open_change,
        } = self;
        let name = model_menu_label(slot);
        // Named for what it chooses; what it holds is its description, as its text shows.
        let trigger = app_button(id.clone(), ButtonRole::Neutral)
            .label(label.clone())
            .outline()
            .dropdown_caret(true)
            .accessibility_label(name)
            .aria_description(label)
            .when(small, Sizable::small);
        let body = PickerBody {
            id: id.clone(),
            harness,
            catalog: Rc::new(catalog),
            value: Rc::new(value),
            offers_other,
            on_change,
        };
        Popover::new(SharedString::from(format!("{id}-popover")))
            .anchor(anchor)
            .p_0()
            .trigger(trigger)
            .when_some(on_open_change, |popover, on_open_change| {
                popover.on_open_change(move |open, window, cx| on_open_change(*open, window, cx))
            })
            .content(move |_, window, cx| body.render(window, cx))
    }
}

struct PickerBody {
    id: SharedString,
    harness: HarnessId,
    catalog: Rc<ModelCatalog>,
    value: Rc<ModelValue>,
    offers_other: bool,
    on_change: OnModelChange,
}

impl PickerBody {
    fn render(
        &self,
        window: &mut Window,
        cx: &mut gpui::Context<gpui_component::popover::PopoverState>,
    ) -> AnyElement {
        let popover = cx.entity();
        let mut opened = false;
        let command = window.use_keyed_state(
            SharedString::from(format!("{}-command", self.id)),
            cx,
            |window, cx| {
                opened = true;
                CommandState::new(window, cx)
            },
        );
        let query = command.read(cx).query(cx);
        let listed = self.catalog.matching(&query);
        let mut picks: Vec<ModelPick> = listed
            .iter()
            .map(|model| ModelPick::Chosen(model.id.clone()))
            .collect();
        if opened {
            // Opening highlights the checked model, so Enter keeps it and arrows start there.
            let checked = picks.iter().position(|pick| *pick == self.value.pick);
            let command = command.clone();
            window.defer(cx, move |window, cx| {
                command.update(cx, |command, cx| {
                    command.focus(window, cx);
                    if let Some(row) = checked {
                        command.set_selected_index(Some(IndexPath::new(row)), window, cx);
                    }
                });
            });
        }
        let items: Vec<CommandItem> = listed
            .iter()
            .map(|model| {
                let checked = self.value.pick == ModelPick::Chosen(model.id.clone());
                let (name, description) = (
                    SharedString::from(model.name.clone()),
                    SharedString::from(model.description.clone()),
                );
                CommandItem::new()
                    .label(name.clone())
                    .checked(checked)
                    .child(move |_, cx| model_row(&name, &description, cx))
            })
            .collect();
        let mut palette = Command::new(&command)
            .filterable(false)
            .bordered(false)
            .bg(gpui::transparent_black())
            .placeholder(search_placeholder(self.harness))
            .max_h(px(LIST_MAX_HEIGHT))
            .items(items)
            .empty(|_, _, cx| {
                div()
                    .py_4()
                    .w_full()
                    .text_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(NO_MATCHING_MODEL)
            });
        if self.offers_other {
            if !picks.is_empty() {
                palette = palette.separator();
            }
            palette = palette.item(
                CommandItem::new()
                    .label(OTHER_MODEL)
                    .checked(self.value.pick == ModelPick::Other),
            );
            picks.push(ModelPick::Other);
        }
        let (catalog, value, on_change) = (
            Rc::clone(&self.catalog),
            Rc::clone(&self.value),
            Rc::clone(&self.on_change),
        );
        palette = palette.on_confirm(move |index, window, cx| {
            let Some(pick) = picks.get(index.row).cloned() else {
                return;
            };
            let other = pick == ModelPick::Other;
            on_change(catalog.with_model(&value, pick), window, cx);
            // Another model keeps the popover open, so its effort can be set next; Other
            // model ID… closes it, as its field under the row takes focus.
            if other {
                popover.update(cx, |popover, cx| popover.dismiss(window, cx));
            }
        });
        if !self.catalog.efforts(&self.value.pick).is_empty() {
            let row = EffortRow {
                id: self.id.clone(),
                harness: self.harness,
                catalog: Rc::clone(&self.catalog),
                value: Rc::clone(&self.value),
                on_change: Rc::clone(&self.on_change),
            };
            palette = palette.footer(move |_, _, cx| row.render(cx));
        }
        v_flex()
            .id(SharedString::from(format!("{}-body", self.id)))
            .test_support()
            .w(px(PICKER_WIDTH))
            .child(palette)
            .into_any_element()
    }
}

fn model_row(name: &SharedString, description: &SharedString, cx: &App) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().truncate().child(name.clone()))
        .when(!description.is_empty(), |this| {
            this.child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(description.clone()),
            )
        })
        .into_any_element()
}

struct EffortRow {
    id: SharedString,
    harness: HarnessId,
    catalog: Rc<ModelCatalog>,
    value: Rc<ModelValue>,
    on_change: OnModelChange,
}

impl EffortRow {
    fn render(&self, cx: &App) -> AnyElement {
        let options = std::iter::once(None).chain(
            self.catalog
                .efforts(&self.value.pick)
                .iter()
                .cloned()
                .map(Some),
        );
        let radios = options.enumerate().map(|(index, effort)| {
            let label = SharedString::from(
                effort
                    .as_ref()
                    .map_or(DEFAULT_EFFORT, EvalEffort::label)
                    .to_owned(),
            );
            let (value, on_change) = (Rc::clone(&self.value), Rc::clone(&self.on_change));
            choice(
                (SharedString::from(format!("{}-effort", self.id)), index),
                label.clone(),
                self.value.effort == effort,
                false,
                cx,
            )
            .h(px(24.))
            .px_2()
            .text_sm()
            .child(label)
            .on_change(move |_, _, window, cx| {
                on_change(
                    ModelValue {
                        pick: value.pick.clone(),
                        effort: effort.clone(),
                    },
                    window,
                    cx,
                );
            })
        });
        v_flex()
            .gap_1p5()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(EFFORT),
            )
            .child(
                RadioGroup::new(SharedString::from(format!("{}-effort-group", self.id)))
                    .aria_label(effort_label(self.harness))
                    .axis(Axis::Horizontal)
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(radios),
            )
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "model_picker_tests.rs"]
mod tests;
