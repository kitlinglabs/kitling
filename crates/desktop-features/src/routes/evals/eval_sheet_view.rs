//! The Add eval sheet (docs/evals-plan.md, Desktop; E3 and E4): a dialog over the Evals page that
//! reads the skill's head, drafts cases from its `SKILL.md` (or opens the cases it has), lets the
//! person edit them in one scrolling list, and saves them as a new version of the skill.
//!
//! Its state and words are [`super::eval_sheet`]; this entity keeps one growing text field per
//! case, reports each edit there, and runs the read, the draft and the save. Drafting is the
//! app's (`desktop_app::eval_drafts`), so tests and the verify sandbox never start Claude Code.

use super::eval_setup::{ModelMenu, ModelPick, SetupProblem};
use super::eval_setup_view::{OnModelPick, model_menu};
use super::eval_sheet::{
    self as copy, AfterSave, CaseSection, PassesWhen, SheetCase, SheetModel, SheetModelRow,
    SheetModels, SheetPhase, SheetProblem,
};
use super::evals_presenters::change_failed;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use desktop_app::eval_drafts::{DraftCancel, DraftResult, EvalDrafts};
use desktop_app::supervisor::{LibraryRequestHandle, SupervisorRequestError};
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button};
use desktop_ui::primitives::status::{Tone, muted_line, status_line, ticking_busy_line};
use domain::eval_drafting::DraftSource;
use domain::eval_suite::{EvalSuite, ModelPins};
use domain::eval_suite_reader::{
    DraftCase, SuiteFile, SuiteReadError, read_suite, set_models, suite_files,
};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_estimate::{Parallelism, TrialStats};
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
    checkbox::Checkbox,
    h_flex,
    input::{IndentInline, Input, InputEvent, InputState, OutdentInline, Textarea, TextareaState},
    menu::DropdownMenu as _,
    v_flex,
};
use runtime::harness_catalog::display_name;
use runtime::outcomes::LibraryMutationUpdate;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The sheet's width; a narrow window shrinks it.
pub(super) const EVAL_SHEET_WIDTH: f32 = 640.;

/// The most rows a case's field grows to before it scrolls.
const FIELD_MAX_ROWS: usize = 8;

/// How tall the model editor's harness rows grow before they scroll: about three harnesses.
const MODEL_ROWS_MAX_HEIGHT: f32 = 132.;

/// How often the drafting line's elapsed time moves on.
const DRAFT_TICK: Duration = Duration::from_secs(1);

/// The files a save writes: each path in the skill folder, and its bytes.
pub(super) type SuiteFileBytes = Vec<(String, Vec<u8>)>;

/// The skill the sheet is for, and the head it builds on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetTarget {
    pub(super) resource_id: ResourceId,
    pub(super) name: String,
    pub(super) head: (RevisionId, u32),
}

/// What the sheet read of the head: what a draft reads (its `SKILL.md` and invocation policy),
/// the files Save keeps, and the cases it has.
pub(super) struct SheetSource {
    draft: DraftSource,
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
        let entrypoint = files
            .iter()
            .find(|(path, _)| *path == revision.revision.entrypoint_path)
            .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default();
        let suite = read_suite(&suite_inputs(&files)).map_err(|error| error.to_string());
        Self {
            draft: DraftSource::of_revision(&revision.revision, &entrypoint),
            files,
            suite,
        }
    }
}

#[cfg(test)]
impl SheetSource {
    /// Test hook: a head that drafts from `draft`, with `files`.
    pub(super) fn for_test(draft: DraftSource, files: Vec<(String, Vec<u8>)>) -> Self {
        let suite = read_suite(&suite_inputs(&files)).map_err(|error| error.to_string());
        Self {
            draft,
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
/// `evals/config.toml` naming exactly `models`, so every saved eval names its models.
pub(super) fn saved_files(
    files: &[(String, Vec<u8>)],
    drafts: &[DraftCase],
    models: &BTreeMap<HarnessId, String>,
) -> Result<Vec<(String, Vec<u8>)>, SuiteReadError> {
    set_models(suite_files(&suite_inputs(files), drafts)?, models)
}

/// What the sheet tells the Evals page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EvalSheetEvent {
    /// Save made version `version` of `resource_id` with `cases` cases; `then` says whether a
    /// quick check of it starts.
    Saved {
        resource_id: ResourceId,
        version: u32,
        cases: usize,
        then: AfterSave,
    },
}

/// One case's fields, each growing with its text.
struct CaseFields {
    prompt: Entity<TextareaState>,
    /// A new task's Passes when; `None` for a trigger case or a saved task.
    passes_when: Option<Entity<TextareaState>>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct EvalSheet {
    target: SheetTarget,
    pub(super) model: SheetModel,
    library: Entity<LibrarySessionController>,
    request_handle: Option<LibraryRequestHandle>,
    /// One per case of each section, in [`CaseSection::ALL`]'s order.
    fields: [Vec<CaseFields>; 3],
    source: Option<SheetSource>,
    /// Stops the draft in flight once dropped.
    draft: Option<DraftCancel>,
    /// The draft in flight, answered by [`Self::receive_draft`].
    draft_task: Option<Task<()>>,
    /// When the draft in flight started, on the executor's clock, and the timer that redraws
    /// its elapsed time.
    draft_started: Option<(Instant, Task<()>)>,
    task: Option<Task<()>>,
    focus: FocusHandle,
    /// Earlier trials, for the footer's quick-check estimate.
    stats: TrialStats,
    /// The models Usage saw each harness use, most recent first: the model menus' recent part.
    seen: BTreeMap<HarnessId, Vec<String>>,
    seen_task: Option<Task<()>>,
    /// The typed model ID per harness whose menu holds Other model ID…, made when it is chosen.
    other_fields: BTreeMap<HarnessId, (Entity<InputState>, Subscription)>,
}

impl EventEmitter<EvalSheetEvent> for EvalSheet {}

impl EvalSheet {
    /// The sheet for `target`; it starts reading the skill's head at once. `stats` are the
    /// earlier trials its quick-check estimate is measured from.
    pub(super) fn new(
        target: SheetTarget,
        library: Entity<LibrarySessionController>,
        request_handle: Option<LibraryRequestHandle>,
        stats: TrialStats,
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
            draft_task: None,
            draft_started: None,
            task: None,
            focus: cx.focus_handle(),
            stats,
            seen: BTreeMap::new(),
            seen_task: None,
            other_fields: BTreeMap::new(),
        };
        sheet.read(window, cx);
        sheet.read_models_seen(cx);
        sheet
    }

    /// Reads the models Usage saw each harness use, for the model menus.
    fn read_models_seen(&mut self, cx: &Context<Self>) {
        let Some(handle) = self.request_handle.clone() else {
            return;
        };
        let since = crate::features::relative_time::now_ms(cx)
            .saturating_sub(super::eval_setup_view::USAGE_WINDOW_MS);
        let read = handle.read_harness_models_seen(since, cx);
        self.seen_task = Some(cx.spawn(async move |this, cx| match read.await {
            Ok(seen) => {
                let _ = this.update(cx, |sheet, cx| {
                    sheet.seen = seen.models;
                    cx.notify();
                });
            }
            Err(error) => {
                tracing::warn!(%error, "the eval sheet couldn't read the models Usage saw");
            }
        }));
    }

    /// `harness`'s model menu: its aliases, the models Usage saw it use, and `model` (the one
    /// it holds) when neither lists it.
    fn model_menu(&self, harness: HarnessId, model: &str) -> ModelMenu {
        let mut menu = ModelMenu::of(
            runtime::evals::EvalHarness::of(harness, None).model_aliases,
            self.seen.get(&harness).map_or(&[][..], Vec::as_slice),
        );
        if !model.is_empty() && !self.other_fields.contains_key(&harness) {
            menu.offer(model);
        }
        menu
    }

    /// Reads the head: its `SKILL.md` and any cases it has.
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
        let pins = match &source {
            Ok(SheetSource {
                suite: Ok(Some(suite)),
                ..
            }) => suite.pins().clone(),
            _ => ModelPins::default(),
        };
        let setup = desktop_app::preference_writer::current_eval_setup(cx).0;
        let setup_models = setup.as_ref().map(|setup| setup.models().clone());
        self.model.models = SheetModels::new(&setup_models.unwrap_or_default(), &pins);
        self.other_fields.clear();
        self.source = source.ok();
        self.rebuild_fields(window, cx);
        if draft {
            self.draft(window, cx);
        }
        cx.notify();
    }

    /// Drafts cases from `SKILL.md` with the app's drafter; the busy line counts the time it
    /// takes on the executor's clock, so a test's clock moves it too.
    fn draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.draft_again();
        let Some(source) = self.source.as_ref().map(|source| source.draft.clone()) else {
            self.receive_draft(Err("the skill wasn't read".to_owned()), window, cx);
            return;
        };
        let Some((drafted, cancel)) = EvalDrafts::start(&source, cx) else {
            self.receive_draft(Err("drafting isn't available here".to_owned()), window, cx);
            return;
        };
        self.draft = Some(cancel);
        let ticks = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DRAFT_TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        self.draft_started = Some((cx.background_executor().now(), ticks));
        self.draft_task = Some(cx.spawn_in(window, async move |this, cx| {
            let drafted = drafted.await;
            let _ = this.update_in(cx, |sheet, window, cx| {
                sheet.receive_draft(drafted, window, cx);
            });
        }));
        cx.notify();
    }

    /// How long the draft in flight has taken.
    pub(super) fn draft_elapsed(&self, cx: &App) -> Duration {
        self.draft_started
            .as_ref()
            .map_or(Duration::ZERO, |(started, _)| {
                cx.background_executor()
                    .now()
                    .saturating_duration_since(*started)
            })
    }

    /// The draft answered: its cases join the list after any the person wrote, whose fields
    /// (and the cursor in one) stay as they are.
    pub(super) fn receive_draft(
        &mut self,
        drafted: DraftResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft = None;
        self.draft_started = None;
        self.model.drafted(drafted);
        self.add_missing_fields(window, cx);
        cx.notify();
    }

    /// Write your own cases: the list opens now, the cursor in its first field, while the draft
    /// goes on.
    pub(super) fn write_own(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let added = self.model.write_own();
        self.add_missing_fields(window, cx);
        let first = added.or_else(|| {
            CaseSection::ALL
                .into_iter()
                .find(|section| !self.fields[section.index()].is_empty())
                .map(|section| (section, 0))
        });
        if let Some(fields) =
            first.and_then(|(section, position)| self.fields[section.index()].get(position))
        {
            fields.prompt.read(cx).focus_handle(cx).focus(window, cx);
        }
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
        self.fields = Default::default();
        self.add_missing_fields(window, cx);
    }

    /// Makes fields for the cases past the ones each section already has fields for.
    fn add_missing_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for section in CaseSection::ALL {
            let cases = self.model.cases.cases(section).to_vec();
            let made = self.fields[section.index()].len();
            for case in cases.iter().skip(made) {
                let fields = Self::case_fields(section, case, window, cx);
                self.fields[section.index()].push(fields);
            }
        }
    }

    fn case_fields(
        section: CaseSection,
        case: &SheetCase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> CaseFields {
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, FIELD_MAX_ROWS)
                .placeholder(copy::PROMPT_PLACEHOLDER)
                .default_value(case.prompt.clone())
        });
        let mut subscriptions = vec![cx.subscribe_in(
            &prompt,
            window,
            move |sheet, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    sheet.prompt_changed(section, input, cx);
                }
            },
        )];
        let passes_when = match &case.passes_when {
            PassesWhen::Sentence(sentence) => {
                let field = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(1, FIELD_MAX_ROWS)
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

    fn prompt_changed(
        &mut self,
        section: CaseSection,
        input: &Entity<TextareaState>,
        cx: &mut Context<Self>,
    ) {
        if let Some(position) = self.fields[section.index()]
            .iter()
            .position(|fields| &fields.prompt == input)
        {
            let prompt = input.read(cx).value().to_string();
            self.model.cases.set_prompt(section, position, &prompt);
            cx.notify();
        }
    }

    fn passes_when_changed(&mut self, input: &Entity<TextareaState>, cx: &mut Context<Self>) {
        if let Some(position) = self.fields[CaseSection::Tasks.index()]
            .iter()
            .position(|fields| fields.passes_when.as_ref() == Some(input))
        {
            let sentence = input.read(cx).value().to_string();
            self.model.cases.set_passes_when(position, &sentence);
            cx.notify();
        }
    }

    /// Adds an empty case to `section` and puts the cursor in it.
    pub(super) fn add_case(
        &mut self,
        section: CaseSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self.model.cases.add(section);
        let case = self.model.cases.cases(section)[position].clone();
        let fields = Self::case_fields(section, &case, window, cx);
        fields.prompt.read(cx).focus_handle(cx).focus(window, cx);
        self.fields[section.index()].push(fields);
        cx.notify();
    }

    pub(super) fn remove_case(
        &mut self,
        section: CaseSection,
        position: usize,
        cx: &mut Context<Self>,
    ) {
        let fields = &mut self.fields[section.index()];
        if position < fields.len() {
            fields.remove(position);
            self.model.cases.remove(section, position);
            cx.notify();
        }
    }

    /// Whether Escape or Cancel may close the sheet: not while Save waits for the Library.
    pub(super) fn can_close(&self) -> bool {
        self.model.phase != SheetPhase::Saving
    }

    /// The files Save would write now: the cases and this eval's models.
    pub(super) fn files_to_save(&self) -> Option<Result<SuiteFileBytes, String>> {
        let source = self.source.as_ref()?;
        let models = match self.model.models.chosen() {
            Ok(models) => models,
            Err(problems) => {
                return Some(Err(problems
                    .first()
                    .map(SetupProblem::message)
                    .unwrap_or_default()));
            }
        };
        Some(
            saved_files(&source.files, &self.model.cases.drafts(), &models)
                .map_err(|error| error.to_string()),
        )
    }

    /// Save (`after` [`AfterSave::Close`]) or Save and run quick check: writes the cases, and
    /// the eval's models into `evals/config.toml`, into the head's `evals/` folder as a new
    /// version. A new task without its Passes when stops it, saying so under that task.
    pub(super) fn save(&mut self, after: AfterSave, cx: &mut Context<Self>) {
        if !self.model.can_save() {
            return;
        }
        if !self.model.check_passes_when() {
            cx.notify();
            return;
        }
        let files = match self.files_to_save() {
            None => return,
            Some(Ok(files)) => files,
            Some(Err(error)) => {
                self.model.save_failed(copy::save_failed(&error));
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
        self.model.saving(after);
        let (version, cases) = (self.model.next_version, self.model.save_count());
        self.task = Some(cx.spawn(async move |this, cx| {
            let answer = receiver.recv().await;
            let _ = this.update(cx, |sheet, cx| match answer {
                Ok(LibraryMutationUpdate::Completed { .. }) => cx.emit(EvalSheetEvent::Saved {
                    resource_id,
                    version,
                    cases,
                    then: after,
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
    /// Change: opens the model editor, one model menu per harness row.
    pub(super) fn open_models(&mut self, cx: &mut Context<Self>) {
        self.model.models.editing = true;
        cx.notify();
    }

    /// What `harness`'s model menu holds: Other model ID… while its field shows, else its
    /// model.
    fn model_pick(&self, harness: HarnessId, model: &str) -> ModelPick {
        if self.other_fields.contains_key(&harness) {
            ModelPick::Other
        } else if model.is_empty() {
            ModelPick::Unchosen
        } else {
            ModelPick::Chosen(model.to_owned())
        }
    }

    /// Sets what `harness`'s model menu holds; Other model ID… shows a field to type it in,
    /// focused.
    pub(super) fn pick_model(
        &mut self,
        harness: HarnessId,
        pick: ModelPick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match pick {
            ModelPick::Chosen(model) => {
                self.other_fields.remove(&harness);
                self.model.models.set_model(harness, &model);
            }
            ModelPick::Other => {
                let field = if let Some((field, _)) = self.other_fields.get(&harness) {
                    field.clone()
                } else {
                    let field = cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(super::eval_setup::OTHER_MODEL_PLACEHOLDER)
                    });
                    let changed = cx.subscribe(&field, move |sheet, field, event, cx| {
                        if matches!(event, InputEvent::Change) {
                            let typed = field.read(cx).value().to_string();
                            sheet.model.models.set_model(harness, &typed);
                            cx.notify();
                        }
                    });
                    self.other_fields.insert(harness, (field.clone(), changed));
                    field
                };
                let typed = field.read(cx).value().to_string();
                self.model.models.set_model(harness, &typed);
                field.update(cx, |field, cx| field.focus(window, cx));
            }
            ModelPick::Unchosen => {}
        }
        cx.notify();
    }

    /// Done: closes the model editor, keeping its choices for Save.
    pub(super) fn close_models(&mut self, cx: &mut Context<Self>) {
        self.model.models.editing = false;
        cx.notify();
    }

    /// Ticks or unticks `harness` in the model editor.
    pub(super) fn toggle_model(
        &mut self,
        harness: HarnessId,
        ticked: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.models.toggle(harness, ticked);
        cx.notify();
    }

    /// The footer's estimate line and Change.
    fn render_runs_on(sheet: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let this = sheet.read(cx);
        let shapes = this.model.cases.shapes(
            this.source
                .as_ref()
                .and_then(|source| source.suite.as_ref().ok()?.as_ref()),
        );
        let parallelism = desktop_app::preference_writer::current_eval_setup(cx)
            .0
            .map_or(Parallelism::ONE_PER_HARNESS, |setup| setup.parallelism());
        let line = this.model.models.footer_line(
            &shapes,
            &this.stats,
            parallelism,
            &this.target.resource_id,
        )?;
        let open = sheet.clone();
        Some(
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(muted_line("eval-sheet-runs-on", line, cx)),
                )
                .when(!this.model.models.editing, |this| {
                    this.child(
                        app_button("eval-sheet-change-models", ButtonRole::Neutral)
                            .label(copy::CHANGE_MODELS)
                            .accessibility_label(copy::CHANGE_MODELS_LABEL)
                            .ghost()
                            .small()
                            .on_click(move |_, _, cx| {
                                open.update(cx, Self::open_models);
                            }),
                    )
                })
                .into_any_element(),
        )
    }

    /// The model editor: one row per harness (tick, name, model field), the problems that stop
    /// Save, and Done.
    fn render_models(sheet: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let this = sheet.read(cx);
        if !this.model.models.editing {
            return None;
        }
        let problems = this.model.models.chosen().err().unwrap_or_default();
        let rows = this
            .model
            .models
            .rows
            .iter()
            .map(|row| this.render_model_row(sheet, row, &problems, cx));
        let no_harness = problems
            .iter()
            .find(|problem| problem.slot().is_none())
            .map(SetupProblem::message);
        let done = sheet.clone();
        // Kept short, as it sits in the footer over the cases: Done beside the title, and the
        // rows scroll past a few harnesses, so opening it never squeezes the list away.
        Some(
            v_flex()
                .id("eval-sheet-models")
                .test_support()
                .role(Role::Group)
                .aria_label(copy::MODELS_TITLE)
                .w_full()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(copy::MODELS_TITLE),
                        )
                        .child(
                            app_button("eval-sheet-models-done", ButtonRole::Neutral)
                                .label(copy::MODELS_DONE)
                                .small()
                                .on_click(move |_, _, cx| done.update(cx, Self::close_models)),
                        ),
                )
                .child(muted_line(
                    "eval-sheet-models-detail",
                    copy::MODELS_DETAIL,
                    cx,
                ))
                .child(
                    v_flex()
                        .id("eval-sheet-model-rows")
                        .gap_2()
                        .max_h(gpui::px(MODEL_ROWS_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .children(rows),
                )
                .when_some(no_harness, |this, message| {
                    this.child(desktop_ui::primitives::status::status_line(
                        "eval-sheet-models-problem",
                        message,
                        desktop_ui::primitives::status::Tone::Error,
                        IconName::TriangleAlert,
                        cx,
                    ))
                })
                .into_any_element(),
        )
    }

    /// One harness's row in the model editor: its tick, name and model menu, the field for a
    /// model typed by hand, and the problem with it that stops Save.
    fn render_model_row(
        &self,
        sheet: &Entity<Self>,
        row: &SheetModelRow,
        problems: &[SetupProblem],
        cx: &App,
    ) -> impl IntoElement {
        let harness = row.harness;
        let toggle = sheet.clone();
        let pick = self.model_pick(harness, &row.model);
        let menu = self.model_menu(harness, &row.model);
        let label = match &pick {
            ModelPick::Chosen(model) => model.clone(),
            ModelPick::Other => super::eval_setup::OTHER_MODEL.to_owned(),
            ModelPick::Unchosen => super::eval_setup::CHOOSE_MODEL.to_owned(),
        };
        let on_pick: OnModelPick = {
            let sheet = sheet.clone();
            Rc::new(move |pick, window, cx| {
                sheet.update(cx, |sheet, cx| sheet.pick_model(harness, pick, window, cx));
            })
        };
        let typed = self
            .other_fields
            .get(&harness)
            .map(|(field, _)| field.clone());
        let problem = problems
            .iter()
            .find(|problem| problem.slot() == Some(super::eval_setup::ModelSlot::Harness(harness)))
            .map(SetupProblem::message);
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .id(SharedString::from(format!(
                        "eval-sheet-model-{}",
                        harness.wire_value()
                    )))
                    .test_support()
                    .role(Role::Group)
                    .aria_label(display_name(harness))
                    .gap_3()
                    .items_center()
                    .child(
                        Checkbox::new(SharedString::from(format!(
                            "eval-sheet-model-tick-{}",
                            harness.wire_value()
                        )))
                        .accessibility_label(display_name(harness))
                        .checked(row.ticked)
                        .on_click(move |ticked, _, cx| {
                            let ticked = *ticked;
                            toggle.update(cx, |sheet, cx| {
                                sheet.toggle_model(harness, ticked, cx);
                            });
                        }),
                    )
                    .child(div().flex_1().min_w_0().child(display_name(harness)))
                    .when(row.ticked, |this| {
                        this.child(
                            app_button(
                                SharedString::from(format!(
                                    "eval-sheet-model-menu-{}",
                                    harness.wire_value()
                                )),
                                ButtonRole::Neutral,
                            )
                            .label(label)
                            .outline()
                            .small()
                            .dropdown_caret(true)
                            .accessibility_label(copy::sheet_model_label(harness))
                            .dropdown_menu(move |popup, _, _| {
                                model_menu(popup, &menu, &pick, &on_pick)
                            }),
                        )
                    }),
            )
            .when_some(typed.filter(|_| row.ticked), |this, field| {
                this.child(
                    div()
                        .pl(gpui::px(28.))
                        .child(Input::new(&field).small().aria_label(
                            super::eval_setup::other_model_label(
                                super::eval_setup::ModelSlot::Harness(harness),
                            ),
                        )),
                )
            })
            .when_some(problem.filter(|_| row.ticked), |this, message| {
                this.child(desktop_ui::primitives::status::status_line(
                    SharedString::from(format!(
                        "eval-sheet-model-problem-{}",
                        harness.wire_value()
                    )),
                    message,
                    desktop_ui::primitives::status::Tone::Error,
                    IconName::TriangleAlert,
                    cx,
                ))
            })
    }
}

impl EvalSheet {
    /// The footer, pinned under the cases: the quick check's estimate with Change (and the
    /// model editor it opens), what Save makes, Cancel, Save, and Save and run quick check
    /// (the primary one for a first eval).
    pub(super) fn footer(sheet: &Entity<Self>, cx: &App) -> AnyElement {
        let model = &sheet.read(cx).model;
        let saving = model.phase == SheetPhase::Saving;
        let shows_cases = model.shows_cases();
        let primary = model.primary_save();
        let save_button = |after: AfterSave| {
            let (id, label) = match after {
                AfterSave::Close => ("eval-sheet-save", copy::save_label(model.save_count())),
                AfterSave::RunQuickCheck => (
                    "eval-sheet-save-and-run",
                    copy::SAVE_AND_RUN_QUICK_CHECK.to_owned(),
                ),
            };
            let in_flight = saving && model.after_save == after;
            let save = sheet.clone();
            app_button(
                id,
                if after == primary {
                    ButtonRole::Primary
                } else {
                    ButtonRole::Neutral
                },
            )
            .label(if in_flight {
                copy::SAVING.to_owned()
            } else {
                label
            })
            .loading(in_flight)
            .disabled(!model.can_save())
            .on_click(move |_, _, cx| save.update(cx, |sheet, cx| sheet.save(after, cx)))
        };
        let buttons = h_flex()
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
                this.child(save_button(AfterSave::Close))
                    .child(save_button(AfterSave::RunQuickCheck))
            });
        v_flex()
            .id("eval-sheet-footer")
            .w_full()
            .gap_3()
            .when(shows_cases, |this| {
                this.children(Self::render_runs_on(sheet, cx))
                    .children(Self::render_models(sheet, cx))
            })
            .child(buttons)
            .into_any_element()
    }

    /// What went wrong, with Try again when it can help, and Write your own cases beside it
    /// when a draft failed before the list was open (E3's failed state).
    fn render_problem(&self, problem: &SheetProblem, cx: &Context<Self>) -> AnyElement {
        let message = problem.message();
        let write_own = matches!(problem, SheetProblem::Draft(_)) && self.model.offers_write_own();
        v_flex()
            .id("eval-sheet-problem")
            .test_support()
            .role(Role::Alert)
            .aria_label(message.clone())
            .gap_2()
            .child(Alert::error("eval-sheet-alert", message))
            .when(problem.retries() || write_own, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .when(problem.retries(), |this| {
                            this.child(
                                app_button("eval-sheet-retry", ButtonRole::Neutral)
                                    .label(copy::TRY_AGAIN)
                                    .on_click(cx.listener(|sheet, _, window, cx| {
                                        sheet.retry(window, cx);
                                    })),
                            )
                        })
                        .when(write_own, |this| this.child(Self::write_own_button(cx))),
                )
            })
            .into_any_element()
    }

    fn write_own_button(cx: &Context<Self>) -> impl IntoElement {
        app_button("eval-sheet-write-own", ButtonRole::Neutral)
            .label(copy::WRITE_YOUR_OWN)
            .on_click(cx.listener(|sheet, _, window, cx| sheet.write_own(window, cx)))
    }

    /// While only the draft shows (E3): how long it usually takes (or that it is taking
    /// longer) under the busy line, and Write your own cases.
    fn render_drafting(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let elapsed = self.draft_elapsed(cx);
        let model = desktop_app::preference_writer::current_eval_setup(cx)
            .0
            .map(|setup| setup.drafting_model().as_str().to_owned());
        let note = self.model.drafting_note(elapsed, model.as_deref())?;
        Some(
            v_flex()
                .gap_3()
                .items_start()
                .child(muted_line("eval-sheet-drafting-note", note, cx))
                .child(Self::write_own_button(cx))
                .into_any_element(),
        )
    }

    fn remove_button(section: CaseSection, position: usize, cx: &Context<Self>) -> AnyElement {
        icon_button(
            SharedString::from(format!("eval-sheet-remove-{}-{position}", section.index())),
            copy::remove_label(section, position),
            IconName::Minus,
            cx,
        )
        .on_click(cx.listener(move |sheet, _, _, cx| sheet.remove_case(section, position, cx)))
        .into_any_element()
    }

    /// A muted label before a task's field: "Passes when", "Files".
    fn field_label(text: &'static str, cx: &Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .w(gpui::px(84.))
            .pt_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child(text)
            .into_any_element()
    }

    /// One case: its prompt, growing to fit, and its remove button; a task also shows what it
    /// passes when (with the error Save left there) and the files it starts from.
    fn render_case(&self, section: CaseSection, position: usize, cx: &Context<Self>) -> AnyElement {
        let (Some(fields), Some(case)) = (
            self.fields[section.index()].get(position),
            self.model.cases.cases(section).get(position),
        ) else {
            return div().into_any_element();
        };
        let busy = self.model.phase == SheetPhase::Saving;
        let prompt = h_flex()
            .w_full()
            .gap_2()
            .items_start()
            .child(
                div().flex_1().min_w_0().child(
                    Textarea::new(&fields.prompt)
                        .aria_label(copy::prompt_label(section, position))
                        .appearance(true)
                        .disabled(busy)
                        .w_full(),
                ),
            )
            .child(Self::remove_button(section, position, cx));
        if section != CaseSection::Tasks {
            return prompt.into_any_element();
        }
        let passes_when = match (&fields.passes_when, &case.passes_when) {
            (Some(field), _) => Textarea::new(field)
                .aria_label(copy::passes_when_label(position))
                .appearance(true)
                .disabled(busy)
                .w_full()
                .into_any_element(),
            (None, PassesWhen::Kept(kept)) => div()
                .id(SharedString::from(format!("eval-sheet-kept-{position}")))
                .test_support()
                .role(Role::Label)
                .aria_label(kept.clone())
                .pt_1()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(kept.clone())
                .into_any_element(),
            (None, _) => div().into_any_element(),
        };
        let empty = self.model.says_passes_when_is_empty(case);
        let files = copy::files_line(&case.files);
        v_flex()
            .id(SharedString::from(format!("eval-sheet-task-{position}")))
            .test_support()
            .role(Role::Group)
            .aria_label(copy::prompt_label(section, position))
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(prompt)
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(Self::field_label(copy::PASSES_WHEN, cx))
                    .child(v_flex().flex_1().min_w_0().gap_1().child(passes_when).when(
                        empty,
                        |this| {
                            this.child(status_line(
                                SharedString::from(format!(
                                    "eval-sheet-passes-when-empty-{position}"
                                )),
                                copy::PASSES_WHEN_EMPTY,
                                Tone::Error,
                                IconName::TriangleAlert,
                                cx,
                            ))
                        },
                    )),
            )
            .when_some(files, |this, files| {
                this.child(
                    h_flex()
                        .gap_2()
                        .items_start()
                        .child(Self::field_label(copy::FILES, cx))
                        .child(div().flex_1().min_w_0().pt_1().child(muted_line(
                            SharedString::from(format!("eval-sheet-files-{position}")),
                            files,
                            cx,
                        ))),
                )
            })
            .into_any_element()
    }

    /// One section of the list: its heading (what its cases pass on) with the cases Save
    /// writes of it, its cases, and its add button.
    fn render_section(&self, section: CaseSection, cx: &Context<Self>) -> AnyElement {
        let count = self.model.cases.cases(section).len();
        v_flex()
            .id(SharedString::from(format!(
                "eval-sheet-section-{}",
                section.index()
            )))
            .test_support()
            .role(Role::Group)
            .aria_label(self.model.section_label(section))
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_baseline()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(section.name()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.model.cases.filled(section).to_string()),
                    ),
            )
            .children((0..count).map(|position| self.render_case(section, position, cx)))
            .child(
                // Pulled out by the ghost button's padding, so its icon lines up with the fields.
                h_flex().ml_neg_2p5().child(
                    app_button(
                        SharedString::from(format!("eval-sheet-add-{}", section.index())),
                        ButtonRole::Neutral,
                    )
                    .label(section.add_label())
                    .accessibility_label(section.add_accessible_label())
                    .icon(IconName::Plus)
                    .ghost()
                    .disabled(self.model.phase == SheetPhase::Saving)
                    .on_click(cx.listener(move |sheet, _, window, cx| {
                        sheet.add_case(section, window, cx);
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
        // Announced once by its steady name; only the shown time ticks.
        let busy = model.busy_label().zip(model.busy(self.draft_elapsed(cx)));
        // Write your own cases sits in the failure's alert when a draft failed.
        let drafting = model
            .problem
            .is_none()
            .then(|| self.render_drafting(cx))
            .flatten();
        v_flex()
            .id("eval-sheet")
            .test_support()
            .track_focus(&self.focus)
            .role(Role::Group)
            .aria_label(copy::title(&model.name))
            // Tab and Shift-Tab move through the list instead of indenting a field, so the
            // keyboard goes case by case, section by section, then to the footer.
            .capture_action(|_: &IndentInline, window, cx| {
                cx.stop_propagation();
                window.focus_next(cx);
            })
            .capture_action(|_: &OutdentInline, window, cx| {
                cx.stop_propagation();
                window.focus_prev(cx);
            })
            .w_full()
            .gap_4()
            .children(
                model
                    .subtitle()
                    .map(|subtitle| muted_line("eval-sheet-subtitle", subtitle, cx)),
            )
            .children(busy.map(|(label, shown)| {
                ticking_busy_line("eval-sheet-busy", label, shown, cx).into_any_element()
            }))
            .children(drafting)
            .children(
                model
                    .problem
                    .as_ref()
                    .map(|problem| self.render_problem(problem, cx)),
            )
            .when(model.shows_cases(), |this| {
                this.children(CaseSection::ALL.map(|section| self.render_section(section, cx)))
            })
    }
}
