//! The Add eval sheet (docs/evals-plan.md, Desktop): a dialog over the Evals page that reads the
//! skill's head, drafts cases from its description (or opens the cases it has), lets the person
//! edit them in three tabs, and saves them as a new version of the skill.
//!
//! Its state and words are [`super::eval_sheet`]; this entity keeps one text field per case,
//! reports each edit there, and runs the read, the draft and the save. Drafting is the app's
//! (`desktop_app::eval_drafts`), so tests and the verify sandbox never start Claude Code.

use super::eval_sheet::{
    self as copy, CaseTab, PassesWhen, SheetCase, SheetModel, SheetPhase, SheetProblem,
};
use super::evals_presenters::change_failed;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use desktop_app::eval_drafts::{DraftCancel, DraftResult, EvalDrafts};
use desktop_app::supervisor::{LibraryRequestHandle, SupervisorRequestError};
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button};
use desktop_ui::primitives::status::{busy_line, muted_line};
use domain::eval_suite::EvalSuite;
use domain::eval_suite_reader::{
    DraftCase, SuiteFile, SuiteReadError, read_suite, suite_files, with_models,
};
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_records::EvalRevision;
use engine::mutations::LibraryMutation;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Render,
    Role, SharedString, Subscription, Task, Window, div, prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _,
    alert::Alert,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    tab::{Tab, TabBar},
    v_flex,
};
use runtime::outcomes::LibraryMutationUpdate;
use runtime::preferences::eval_setup::EvalSetup;
use std::collections::BTreeMap;

/// The sheet's width; a narrow window shrinks it.
pub(super) const EVAL_SHEET_WIDTH: f32 = 640.;

/// The skill the sheet is for, and the head it builds on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetTarget {
    pub(super) resource_id: ResourceId,
    pub(super) name: String,
    pub(super) head: (RevisionId, u32),
}

/// What the sheet read of the head: the description it drafts from, the files Save keeps, and
/// the cases it has.
pub(super) struct SheetSource {
    description: String,
    files: Vec<(String, Vec<u8>)>,
    suite: Result<Option<EvalSuite>, String>,
}

impl SheetSource {
    /// The head Revision as the sheet uses it.
    pub(super) fn of(revision: EvalRevision) -> Self {
        let files: Vec<(String, Vec<u8>)> = revision
            .files
            .into_iter()
            .map(|(file, bytes)| (file.relative_path, bytes))
            .collect();
        let suite = read_suite(&suite_inputs(&files)).map_err(|error| error.to_string());
        Self {
            description: revision.revision.description.clone(),
            files,
            suite,
        }
    }
}

#[cfg(test)]
impl SheetSource {
    /// Test hook: a head described by `description` with `files`.
    pub(super) fn for_test(description: &str, files: Vec<(String, Vec<u8>)>) -> Self {
        let suite = read_suite(&suite_inputs(&files)).map_err(|error| error.to_string());
        Self {
            description: description.to_owned(),
            files,
            suite,
        }
    }
}

fn suite_inputs(files: &[(String, Vec<u8>)]) -> Vec<SuiteFile<'_>> {
    files
        .iter()
        .map(|(path, bytes)| SuiteFile {
            relative_path: path,
            content: bytes,
        })
        .collect()
}

/// The files Save writes: the head's `evals/` folder with `drafts` as its cases, and
/// `evals/config.toml` naming Set up evals' model for each harness `setup` runs in that the
/// eval names none for, so every saved eval names its models.
pub(super) fn saved_files(
    files: &[(String, Vec<u8>)],
    drafts: &[DraftCase],
    setup: Option<&EvalSetup>,
) -> Result<Vec<(String, Vec<u8>)>, SuiteReadError> {
    let written = suite_files(&suite_inputs(files), drafts)?;
    let models = setup.map_or_else(BTreeMap::new, |setup| {
        setup
            .models()
            .iter()
            .map(|(harness, model)| (*harness, model.as_str().to_owned()))
            .collect()
    });
    with_models(written, &models)
}

/// What the sheet tells the Evals page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EvalSheetEvent {
    /// Save made version `version` of `resource_id` with `cases` cases.
    Saved {
        resource_id: ResourceId,
        version: u32,
        cases: usize,
    },
}

/// One case's fields.
struct CaseFields {
    prompt: Entity<InputState>,
    /// A new task's Passes when; `None` for a trigger case or a saved task.
    passes_when: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct EvalSheet {
    target: SheetTarget,
    pub(super) model: SheetModel,
    library: Entity<LibrarySessionController>,
    request_handle: Option<LibraryRequestHandle>,
    /// One per case of each tab, in [`CaseTab::ALL`]'s order.
    fields: [Vec<CaseFields>; 3],
    source: Option<SheetSource>,
    /// Stops the draft in flight once dropped.
    draft: Option<DraftCancel>,
    task: Option<Task<()>>,
    focus: FocusHandle,
}

impl EventEmitter<EvalSheetEvent> for EvalSheet {}

impl EvalSheet {
    /// The sheet for `target`; it starts reading the skill's head at once.
    pub(super) fn new(
        target: SheetTarget,
        library: Entity<LibrarySessionController>,
        request_handle: Option<LibraryRequestHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut sheet = Self {
            model: SheetModel::new(&target.name, target.head.1),
            target,
            library,
            request_handle,
            fields: Default::default(),
            source: None,
            draft: None,
            task: None,
            focus: cx.focus_handle(),
        };
        sheet.read(window, cx);
        sheet
    }

    /// Reads the head: its description and any cases it has.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(handle) = self.request_handle.clone() else {
            self.receive_source(Err(SupervisorRequestError::NotOpen.to_string()), window, cx);
            return;
        };
        let (revision_id, _) = self.target.head.clone();
        let read = handle.read_eval_revision(self.target.resource_id.clone(), revision_id, cx);
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let source = read
                .await
                .map(SheetSource::of)
                .map_err(|error| error.to_string());
            let _ = this.update_in(cx, |sheet, window, cx| {
                sheet.receive_source(source, window, cx);
            });
        }));
    }

    /// The head was read: open its cases, or draft some.
    pub(super) fn receive_source(
        &mut self,
        source: Result<SheetSource, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = match &source {
            Ok(source) => self.model.read(
                source
                    .suite
                    .as_ref()
                    .map(Option::as_ref)
                    .map_err(Clone::clone),
            ),
            Err(reason) => self.model.read(Err(reason.clone())),
        };
        self.source = source.ok();
        self.rebuild_fields(window, cx);
        if draft {
            self.draft(window, cx);
        }
        cx.notify();
    }

    /// Drafts cases from the description with the app's drafter.
    fn draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.draft_again();
        let description = self
            .source
            .as_ref()
            .map(|source| source.description.clone())
            .unwrap_or_default();
        let Some((drafted, cancel)) = EvalDrafts::start(&self.target.name, &description, cx) else {
            self.receive_draft(Err("drafting isn't available here".to_owned()), window, cx);
            return;
        };
        self.draft = Some(cancel);
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let drafted = drafted.await;
            let _ = this.update_in(cx, |sheet, window, cx| {
                sheet.receive_draft(drafted, window, cx);
            });
        }));
        cx.notify();
    }

    /// The draft answered.
    pub(super) fn receive_draft(
        &mut self,
        drafted: DraftResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft = None;
        self.model.drafted(drafted);
        self.rebuild_fields(window, cx);
        cx.notify();
    }

    /// Try again: reads the head again, or drafts again.
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.problem {
            Some(SheetProblem::Read(_)) => {
                self.model = SheetModel::new(&self.target.name, self.target.head.1);
                self.read(window, cx);
            }
            Some(SheetProblem::Draft(_)) => self.draft(window, cx),
            Some(SheetProblem::Save(_)) | None => {}
        }
        cx.notify();
    }

    fn rebuild_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for tab in CaseTab::ALL {
            let fields = self
                .model
                .cases
                .cases(tab)
                .iter()
                .map(|case| Self::case_fields(tab, case, window, cx))
                .collect();
            self.fields[tab.index()] = fields;
        }
    }

    fn case_fields(
        tab: CaseTab,
        case: &SheetCase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> CaseFields {
        let prompt = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(copy::PROMPT_PLACEHOLDER)
                .default_value(case.prompt.clone())
        });
        let mut subscriptions = vec![cx.subscribe_in(
            &prompt,
            window,
            move |sheet, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    sheet.prompt_changed(tab, input, cx);
                }
            },
        )];
        let passes_when = match &case.passes_when {
            PassesWhen::Sentence(sentence) => {
                let field = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(copy::PASSES_WHEN_PLACEHOLDER)
                        .default_value(sentence.clone())
                });
                subscriptions.push(cx.subscribe_in(
                    &field,
                    window,
                    |sheet, input, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            sheet.passes_when_changed(input, cx);
                        }
                    },
                ));
                Some(field)
            }
            PassesWhen::Trigger | PassesWhen::Kept(_) => None,
        };
        CaseFields {
            prompt,
            passes_when,
            _subscriptions: subscriptions,
        }
    }

    fn prompt_changed(&mut self, tab: CaseTab, input: &Entity<InputState>, cx: &mut Context<Self>) {
        if let Some(position) = self.fields[tab.index()]
            .iter()
            .position(|fields| &fields.prompt == input)
        {
            let prompt = input.read(cx).value().to_string();
            self.model.cases.set_prompt(tab, position, &prompt);
            cx.notify();
        }
    }

    fn passes_when_changed(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        if let Some(position) = self.fields[CaseTab::Tasks.index()]
            .iter()
            .position(|fields| fields.passes_when.as_ref() == Some(input))
        {
            let sentence = input.read(cx).value().to_string();
            self.model.cases.set_passes_when(position, &sentence);
            cx.notify();
        }
    }

    pub(super) fn select_tab(&mut self, tab: CaseTab, cx: &mut Context<Self>) {
        self.model.tab = tab;
        cx.notify();
    }

    /// Adds an empty case to `tab` and puts the cursor in it.
    pub(super) fn add_case(&mut self, tab: CaseTab, window: &mut Window, cx: &mut Context<Self>) {
        let position = self.model.cases.add(tab);
        let case = self.model.cases.cases(tab)[position].clone();
        let fields = Self::case_fields(tab, &case, window, cx);
        fields.prompt.read(cx).focus_handle(cx).focus(window, cx);
        self.fields[tab.index()].push(fields);
        cx.notify();
    }

    pub(super) fn remove_case(&mut self, tab: CaseTab, position: usize, cx: &mut Context<Self>) {
        let fields = &mut self.fields[tab.index()];
        if position < fields.len() {
            fields.remove(position);
            self.model.cases.remove(tab, position);
            cx.notify();
        }
    }

    /// Whether Escape or Cancel may close the sheet: not while Save waits for the Library.
    pub(super) fn can_close(&self) -> bool {
        self.model.phase != SheetPhase::Saving
    }

    /// Save: writes the cases into the head's `evals/` folder as a new version.
    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        if !self.model.can_save() {
            return;
        }
        let Some(source) = &self.source else {
            return;
        };
        let setup = desktop_app::preference_writer::current_eval_setup(cx).0;
        let files = match saved_files(&source.files, &self.model.cases.drafts(), setup.as_ref()) {
            Ok(files) => files,
            Err(error) => {
                self.model
                    .save_failed(copy::save_failed(&error.to_string()));
                cx.notify();
                return;
            }
        };
        let resource_id = self.target.resource_id.clone();
        let mutation = LibraryMutation::SaveEvalSuite {
            resource_id: resource_id.clone(),
            files,
            expected_head_revision_id: self.target.head.0.clone(),
        };
        let receiver = match submit_resource_mutation(&self.library, mutation, cx) {
            Ok((_, receiver)) => receiver,
            Err(error) => {
                self.model.save_failed(change_failed(error));
                cx.notify();
                return;
            }
        };
        self.model.saving();
        let (version, cases) = (self.model.next_version, self.model.save_count());
        self.task = Some(cx.spawn(async move |this, cx| {
            let answer = receiver.recv().await;
            let _ = this.update(cx, |sheet, cx| match answer {
                Ok(LibraryMutationUpdate::Completed { .. }) => cx.emit(EvalSheetEvent::Saved {
                    resource_id,
                    version,
                    cases,
                }),
                Ok(LibraryMutationUpdate::Error(error)) => {
                    sheet
                        .model
                        .save_failed(copy::save_failed(&error.to_string()));
                    cx.notify();
                }
                Err(_) => {
                    sheet
                        .model
                        .save_failed(copy::save_failed("the Library stopped answering"));
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}

impl EvalSheet {
    /// The footer, pinned under the cases: what Save makes, Cancel, and Save.
    pub(super) fn footer(sheet: &Entity<Self>, cx: &App) -> AnyElement {
        let model = &sheet.read(cx).model;
        let saving = model.phase == SheetPhase::Saving;
        let shows_cases = model.shows_cases();
        let save = sheet.clone();
        h_flex()
            .id("eval-sheet-footer")
            .w_full()
            .gap_2()
            .items_center()
            .child(div().flex_1().min_w_0().when(shows_cases, |this| {
                this.child(muted_line(
                    "eval-sheet-saving-makes",
                    copy::saving_makes(model.next_version),
                    cx,
                ))
            }))
            .child(
                app_button("eval-sheet-cancel", ButtonRole::Neutral)
                    .label(copy::CANCEL)
                    .disabled(saving)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
                    }),
            )
            .when(shows_cases, |this| {
                this.child(
                    app_button("eval-sheet-save", ButtonRole::Primary)
                        .label(if saving {
                            copy::SAVING.to_owned()
                        } else {
                            copy::save_label(model.save_count())
                        })
                        .loading(saving)
                        .disabled(!model.can_save())
                        .on_click(move |_, _, cx| save.update(cx, Self::save)),
                )
            })
            .into_any_element()
    }

    fn render_problem(problem: &SheetProblem, cx: &Context<Self>) -> AnyElement {
        let message = problem.message();
        v_flex()
            .id("eval-sheet-problem")
            .test_support()
            .role(Role::Alert)
            .aria_label(message.clone())
            .gap_2()
            .child(Alert::error("eval-sheet-alert", message))
            .when(problem.retries(), |this| {
                this.child(
                    h_flex().child(
                        app_button("eval-sheet-retry", ButtonRole::Neutral)
                            .label(copy::TRY_AGAIN)
                            .on_click(cx.listener(|sheet, _, window, cx| sheet.retry(window, cx))),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_tabs(&self, cx: &Context<Self>) -> AnyElement {
        let sheet = cx.weak_entity();
        TabBar::new("eval-sheet-tabs")
            .segmented()
            .small()
            .w_full()
            .accessibility_label(copy::TABS_LABEL)
            .selected_index(self.model.tab.index())
            .children(CaseTab::ALL.map(|tab| Tab::new().label(self.model.tab_label(tab)).flex_1()))
            .on_click(move |index, _, cx| {
                if let Some(tab) = CaseTab::ALL.get(*index).copied() {
                    let _ = sheet.update(cx, |sheet, cx| sheet.select_tab(tab, cx));
                }
            })
            .into_any_element()
    }

    fn remove_button(tab: CaseTab, position: usize, cx: &Context<Self>) -> AnyElement {
        icon_button(
            SharedString::from(format!("eval-sheet-remove-{}-{position}", tab.index())),
            copy::remove_label(position),
            IconName::Minus,
            cx,
        )
        .on_click(cx.listener(move |sheet, _, _, cx| sheet.remove_case(tab, position, cx)))
        .into_any_element()
    }

    fn render_case(&self, tab: CaseTab, position: usize, cx: &Context<Self>) -> AnyElement {
        let Some(fields) = self.fields[tab.index()].get(position) else {
            return div().into_any_element();
        };
        let busy = self.model.phase == SheetPhase::Saving;
        let prompt = h_flex()
            .w_full()
            .gap_2()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&fields.prompt)
                        .aria_label(copy::prompt_label(tab, position))
                        .disabled(busy),
                ),
            )
            .child(Self::remove_button(tab, position, cx));
        if tab != CaseTab::Tasks {
            return prompt.into_any_element();
        }
        let kept = match &self
            .model
            .cases
            .cases(tab)
            .get(position)
            .map(|case| &case.passes_when)
        {
            Some(PassesWhen::Kept(kept)) => Some(kept.clone()),
            _ => None,
        };
        let passes_when = match (&fields.passes_when, kept) {
            (Some(field), _) => Input::new(field)
                .aria_label(copy::passes_when_label(position))
                .disabled(busy)
                .into_any_element(),
            (None, Some(kept)) => div()
                .id(SharedString::from(format!("eval-sheet-kept-{position}")))
                .test_support()
                .role(Role::Label)
                .aria_label(kept.clone())
                .text_color(cx.theme().muted_foreground)
                .child(kept)
                .into_any_element(),
            (None, None) => div().into_any_element(),
        };
        v_flex()
            .id(SharedString::from(format!("eval-sheet-task-{position}")))
            .test_support()
            .role(Role::Group)
            .aria_label(copy::prompt_label(tab, position))
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(prompt)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(copy::PASSES_WHEN),
                    )
                    .child(div().flex_1().min_w_0().child(passes_when)),
            )
            .into_any_element()
    }

    fn render_panel(&self, cx: &Context<Self>) -> AnyElement {
        let tab = self.model.tab;
        let count = self.model.cases.cases(tab).len();
        v_flex()
            .id("eval-sheet-panel")
            .test_support()
            .role(Role::TabPanel)
            .aria_label(self.model.tab_label(tab))
            .gap_2()
            .children(
                tab.grader()
                    .map(|grader| muted_line("eval-sheet-grader", grader, cx)),
            )
            .children((0..count).map(|position| self.render_case(tab, position, cx)))
            .child(
                // Pulled out by the ghost button's padding, so its icon lines up with the fields.
                h_flex().ml_neg_2p5().child(
                    app_button("eval-sheet-add", ButtonRole::Neutral)
                        .label(tab.add_label())
                        .icon(IconName::Plus)
                        .ghost()
                        .disabled(self.model.phase == SheetPhase::Saving)
                        .on_click(cx.listener(move |sheet, _, window, cx| {
                            sheet.add_case(tab, window, cx);
                        })),
                ),
            )
            .into_any_element()
    }
}

impl Focusable for EvalSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for EvalSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = &self.model;
        v_flex()
            .id("eval-sheet")
            .test_support()
            .track_focus(&self.focus)
            .role(Role::Group)
            .aria_label(copy::title(&model.name))
            .w_full()
            .gap_4()
            .children(
                model
                    .subtitle()
                    .map(|subtitle| muted_line("eval-sheet-subtitle", subtitle, cx)),
            )
            .children(
                model
                    .busy()
                    .map(|busy| busy_line("eval-sheet-busy", busy, cx).into_any_element()),
            )
            .children(
                model
                    .problem
                    .as_ref()
                    .map(|problem| Self::render_problem(problem, cx)),
            )
            .when(model.shows_cases(), |this| {
                this.child(self.render_tabs(cx))
                    .child(self.render_panel(cx))
            })
    }
}
