//! The Add eval sheet: offers to draft or opens a skill's cases, and saves them as a new version.
//!
//! Its state and words are [`super::eval_sheet`]. Drafting is the app's
//! (`desktop_app::eval_drafts`), so tests and the verify sandbox never start Claude Code.

use super::eval_sheet::{
    self as copy, CaseSection, PassesWhen, SheetCase, SheetModel, SheetPhase, SheetProblem,
};
use super::model_picker::ModelCatalogs;
use super::run_notices::change_failed;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use desktop_app::eval_drafts::{DraftCancel, DraftResult, DraftTarget, EvalDrafts};
use desktop_app::supervisor::{LibraryRequestHandle, SupervisorRequestError};
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, disclosure_button, icon_button,
};
use desktop_ui::primitives::sheet_footer::sheet_footer;
use desktop_ui::primitives::status::{Tone, muted_line, status_line, text_line, ticking_busy_line};
use desktop_ui::primitives::tab_focus::tab_moves_focus;
use domain::eval_drafting::DraftSource;
use domain::eval_suite::EvalSuite;
use domain::eval_suite_reader::{SuiteFile, read_suite, suite_files};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_records::EvalRevision;
use engine::mutations::LibraryMutation;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Render,
    Role, SharedString, Subscription, Task, Window, div, prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
    alert::Alert,
    button::ButtonVariants as _,
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
    tab::{Tab, TabBar},
    v_flex,
};
use runtime::harness_catalog::display_name;
use runtime::outcomes::LibraryMutationUpdate;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

pub(super) const EVAL_SHEET_WIDTH: f32 = 680.;

const FIELD_MAX_ROWS: usize = 8;

const DRAFT_TICK: Duration = Duration::from_secs(1);

pub(super) type SuiteFileBytes = Vec<(String, Vec<u8>)>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetTarget {
    pub(super) resource_id: ResourceId,
    pub(super) name: String,
    pub(super) head: (RevisionId, u32),
}

pub(super) struct SheetSource {
    draft: DraftSource,
    files: Vec<(String, Vec<u8>)>,
    suite: Result<Option<EvalSuite>, String>,
}

impl SheetSource {
    pub(super) fn of(revision: EvalRevision) -> Self {
        let files: Vec<(String, Vec<u8>)> = revision
            .files
            .into_iter()
            .map(|(file, bytes)| (file.relative_path, bytes))
            .collect();
        let entrypoint = files
            .iter()
            .find(|(path, _)| *path == revision.revision.entrypoint_path)
            .map_or_default(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned());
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EvalSheetEvent {
    Saved {
        resource_id: ResourceId,
        version: u32,
        cases: usize,
    },
    /// The save ended after the window moved to another Library.
    SavedElsewhere,
}

struct CaseFields {
    prompt: Entity<TextareaState>,
    passes_when: Option<Entity<TextareaState>>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct EvalSheet {
    target: SheetTarget,
    pub(super) model: SheetModel,
    library: Entity<LibrarySessionController>,
    request_handle: Option<LibraryRequestHandle>,
    fields: [Vec<CaseFields>; 3],
    source: Option<SheetSource>,
    draft: Option<DraftCancel>,
    draft_target: Option<DraftTarget>,
    draft_task: Option<Task<()>>,
    draft_started: Option<(Instant, Task<()>)>,
    task: Option<Task<()>>,
    focus: FocusHandle,
    catalogs: ModelCatalogs,
    probed_ok: Vec<HarnessId>,
    active_section: CaseSection,
    problem_details_open: bool,
    expanded_fixtures: BTreeSet<(usize, usize)>,
}

/// Where the sheet offers drafting with another harness: after a draft failed, as the way on;
/// while one drafts, as a quiet aside.
#[derive(Clone, Copy, Eq, PartialEq)]
enum SwitchDrafter {
    AfterFailure,
    WhileDrafting,
}

impl EventEmitter<EvalSheetEvent> for EvalSheet {}

impl EvalSheet {
    pub(super) fn new(
        target: SheetTarget,
        library: Entity<LibrarySessionController>,
        request_handle: Option<LibraryRequestHandle>,
        probed: &[runtime::evals::environment::EvalHarness],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let probed_ok: Vec<HarnessId> = probed
            .iter()
            .filter(|harness| harness.probed.is_ok())
            .map(|harness| harness.harness)
            .collect();
        let mut sheet = Self {
            model: SheetModel::new(&target.name, target.head.1),
            target,
            library,
            request_handle,
            fields: Default::default(),
            source: None,
            draft: None,
            draft_target: None,
            draft_task: None,
            draft_started: None,
            task: None,
            focus: cx.focus_handle(),
            catalogs: ModelCatalogs::of(probed),
            probed_ok: probed_ok.clone(),
            active_section: CaseSection::Should,
            problem_details_open: false,
            expanded_fixtures: BTreeSet::new(),
        };
        let setup = desktop_app::preference_writer::current_eval_setup(cx).0;
        let has_enabled_drafter = setup.as_ref().map_or_else(
            || {
                probed.is_empty()
                    || probed_ok
                        .iter()
                        .any(|harness| super::eval_setup::supports_helper(*harness))
            },
            |setup| {
                setup.harnesses().any(|harness| {
                    super::eval_setup::supports_helper(harness)
                        && (probed.is_empty() || probed_ok.contains(&harness))
                })
            },
        );
        if !has_enabled_drafter {
            sheet.model.draft_state = super::eval_sheet::DraftState::NoDrafter;
        }
        sheet.read(window, cx);
        sheet
    }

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

    pub(super) fn receive_source(
        &mut self,
        source: Result<SheetSource, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = match &source {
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
        if !start {
            self.active_section = self.first_non_empty_section();
        } else if self.model.draft_state == super::eval_sheet::DraftState::NoDrafter {
            // Drafting would only fail: the person writes the cases, starting now.
            self.write_own(window, cx);
        }
        cx.notify();
    }

    fn draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.drafting_target(cx);
        self.draft_on(target, window, cx);
    }

    /// The harness the person switched drafting to, else the one Evals setup drafts with.
    fn drafting_target(&self, cx: &App) -> Option<DraftTarget> {
        self.draft_target.clone().or_else(|| {
            desktop_app::preference_writer::current_eval_setup(cx)
                .0
                .map(|setup| DraftTarget::of_setup(&setup))
        })
    }

    fn draft_on(
        &mut self,
        target: Option<DraftTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft_target.clone_from(&target);
        self.problem_details_open = false;
        self.model.draft_again();
        let Some(source) = self.source.as_ref().map(|source| source.draft.clone()) else {
            self.receive_draft(Err("the skill wasn't read".to_owned()), window, cx);
            return;
        };
        let Some((drafted, cancel)) = EvalDrafts::start(&source, target, cx) else {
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

    /// Other enabled harnesses (from `EvalSetup`) that can draft cases, excluding the harness
    /// currently used or that just failed. Never includes disabled harnesses.
    fn other_drafters(&self, cx: &App) -> Vec<(DraftTarget, String)> {
        let Some(setup) = desktop_app::preference_writer::current_eval_setup(cx).0 else {
            return Vec::new();
        };
        let current = self
            .draft_target
            .as_ref()
            .map_or_else(|| setup.drafting_harness(), |target| target.harness);
        setup
            .models()
            .iter()
            .filter(|(harness, _)| {
                **harness != current
                    && super::eval_setup::supports_helper(**harness)
                    && (self.probed_ok.is_empty() || self.probed_ok.contains(harness))
            })
            .map(|(harness, model)| {
                let effort = setup.effort_for(*harness).cloned();
                let label = format!(
                    "{} ({})",
                    display_name(*harness),
                    self.catalogs.name(*harness, model.as_str())
                );
                let target = DraftTarget {
                    harness: *harness,
                    model: model.clone(),
                    effort,
                };
                (target, label)
            })
            .collect()
    }

    pub(super) fn draft_elapsed(&self, cx: &App) -> Duration {
        self.draft_started
            .as_ref()
            .map_or(Duration::ZERO, |(started, _)| {
                cx.background_executor()
                    .now()
                    .saturating_duration_since(*started)
            })
    }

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
        if self.model.shows_cases() && self.model.cases.cases(self.active_section).is_empty() {
            self.active_section = self.first_non_empty_section();
        }
        cx.notify();
    }

    fn first_non_empty_section(&self) -> CaseSection {
        CaseSection::ALL
            .into_iter()
            .find(|section| !self.model.cases.cases(*section).is_empty())
            .unwrap_or(CaseSection::Should)
    }

    #[cfg(test)]
    pub(super) fn set_active_section(&mut self, section: CaseSection, cx: &mut Context<Self>) {
        self.active_section = section;
        cx.notify();
    }

    pub(super) fn write_own(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let added = self.model.write_own();
        self.problem_details_open = false;
        self.add_missing_fields(window, cx);
        let first = added.or_else(|| {
            CaseSection::ALL
                .into_iter()
                .find(|section| !self.fields[section.index()].is_empty())
                .map(|section| (section, 0))
        });
        if let Some((section, _)) = first {
            self.active_section = section;
        }
        if let Some(fields) =
            first.and_then(|(section, position)| self.fields[section.index()].get(position))
        {
            fields.prompt.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.problem_details_open = false;
        match self.model.problem {
            Some(SheetProblem::Read(_)) => {
                let draft_state = self.model.draft_state;
                self.model = SheetModel::new(&self.target.name, self.target.head.1);
                if draft_state == super::eval_sheet::DraftState::NoDrafter {
                    self.model.draft_state = draft_state;
                }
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
            if section == CaseSection::Tasks {
                self.expanded_fixtures = self
                    .expanded_fixtures
                    .iter()
                    .filter_map(|&(task_pos, file_idx)| match task_pos.cmp(&position) {
                        std::cmp::Ordering::Less => Some((task_pos, file_idx)),
                        std::cmp::Ordering::Equal => None,
                        std::cmp::Ordering::Greater => Some((task_pos - 1, file_idx)),
                    })
                    .collect();
            }
            cx.notify();
        }
    }

    fn toggle_fixture(&mut self, task_position: usize, file_index: usize, cx: &mut Context<Self>) {
        let key = (task_position, file_index);
        if !self.expanded_fixtures.remove(&key) {
            self.expanded_fixtures.insert(key);
        }
        cx.notify();
    }

    /// Whether Escape or Cancel may close the sheet: not while Save waits for the Library.
    pub(super) fn can_close(&self) -> bool {
        self.model.phase != SheetPhase::Saving
    }

    pub(super) fn has_unsaved_cases(&self) -> bool {
        self.model.has_unsaved_cases()
    }

    pub(super) fn files_to_save(&self) -> Option<Result<SuiteFileBytes, String>> {
        let source = self.source.as_ref()?;
        Some(
            suite_files(&suite_inputs(&source.files), &self.model.cases.drafts())
                .map_err(|error| error.to_string()),
        )
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        if !self.model.can_save() {
            return;
        }
        if !self.model.check_passes_when() {
            self.active_section = CaseSection::Tasks;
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
        let operation = match submit_resource_mutation(&self.library, mutation, cx) {
            Ok(operation) => operation,
            Err(error) => {
                self.model.save_failed(change_failed(error));
                cx.notify();
                return;
            }
        };
        self.model.saving();
        let (version, cases) = (self.model.next_version, self.model.save_count());
        self.task = Some(cx.spawn(async move |this, cx| {
            let answer = operation.answer().await;
            let _ = this.update(cx, |sheet, cx| {
                let session = sheet.library.read(cx).session().read(cx);
                match session.accept(answer) {
                    None => cx.emit(EvalSheetEvent::SavedElsewhere),
                    Some(Ok(LibraryMutationUpdate::Completed { .. })) => {
                        cx.emit(EvalSheetEvent::Saved {
                            resource_id,
                            version,
                            cases,
                        });
                    }
                    Some(Ok(LibraryMutationUpdate::Error(error))) => {
                        sheet
                            .model
                            .save_failed(copy::save_failed(&error.to_string()));
                        cx.notify();
                    }
                    Some(Err(_)) => {
                        sheet
                            .model
                            .save_failed(copy::save_failed("the Library stopped answering"));
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }
}

impl EvalSheet {
    pub(super) fn footer(sheet: &Entity<Self>, cx: &App) -> AnyElement {
        let model = &sheet.read(cx).model;
        let saving = model.phase == SheetPhase::Saving;
        let shows_cases = model.shows_cases();
        let save = sheet.clone();
        let buttons = sheet_footer()
            .child(div().flex_1().min_w_0().when(shows_cases, |this| {
                this.child(muted_line(
                    "eval-sheet-saving-makes",
                    copy::saving_makes(model.save_count(), model.next_version),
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
                        .label(if saving { copy::SAVING } else { copy::SAVE })
                        .loading(saving)
                        .disabled(!model.can_save())
                        .on_click(move |_, _, cx| save.update(cx, Self::save)),
                )
            });
        v_flex()
            .id("eval-sheet-footer")
            .w_full()
            .child(buttons)
            .into_any_element()
    }

    /// Draft with another harness that can: one names it, several open a menu of them. `None`
    /// when no other harness can draft.
    fn switch_harness_button(
        &self,
        place: SwitchDrafter,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let alternatives = self.other_drafters(cx);
        let (id, role, one, several) = match place {
            SwitchDrafter::AfterFailure => (
                "eval-sheet-switch-harness",
                ButtonRole::Primary,
                "Draft with",
                "Draft with another harness",
            ),
            SwitchDrafter::WhileDrafting => (
                "eval-sheet-draft-switch",
                ButtonRole::Neutral,
                "Switch to",
                "Switch harness",
            ),
        };
        let button = app_button(id, role).when(place == SwitchDrafter::WhileDrafting, |button| {
            button.ghost()
        });
        match alternatives.as_slice() {
            [] => None,
            [(target, _)] => {
                let target = target.clone();
                let name = display_name(target.harness);
                Some(
                    button
                        .label(format!("{one} {name}"))
                        .on_click(cx.listener(move |sheet, _, window, cx| {
                            sheet.draft_on(Some(target.clone()), window, cx);
                        }))
                        .into_any_element(),
                )
            }
            many => {
                let many = many.to_vec();
                let view = cx.weak_entity();
                Some(
                    button
                        .label(several)
                        .dropdown_caret(true)
                        .dropdown_menu(move |popup, _, _| {
                            many.iter().fold(popup, |popup, (target, label)| {
                                let target = target.clone();
                                let view = view.clone();
                                popup.item(PopupMenuItem::new(label.clone()).on_click(
                                    move |_, window, cx| {
                                        let _ = view.update(cx, |sheet, cx| {
                                            sheet.draft_on(Some(target.clone()), window, cx);
                                        });
                                    },
                                ))
                            })
                        })
                        .into_any_element(),
                )
            }
        }
    }

    fn render_problem(&self, problem: &SheetProblem, cx: &Context<Self>) -> AnyElement {
        let (summary, details) = problem.summary_and_details();
        let is_draft = matches!(problem, SheetProblem::Draft(_));
        let write_own = is_draft && self.model.offers_write_own();
        let switch_button = is_draft
            .then(|| self.switch_harness_button(SwitchDrafter::AfterFailure, cx))
            .flatten();
        let auth_write_primary = switch_button.is_none() && write_own && problem.is_auth_failure();
        let retry_role = if switch_button.is_none() && !auth_write_primary {
            ButtonRole::Primary
        } else {
            ButtonRole::Neutral
        };
        let write_role = if auth_write_primary {
            ButtonRole::Primary
        } else {
            ButtonRole::Neutral
        };
        let details_open = self.problem_details_open;
        let theme = cx.theme();
        v_flex()
            .id("eval-sheet-problem")
            .test_support()
            .role(Role::Alert)
            .aria_label(summary.clone())
            .gap_3()
            .child(Alert::error("eval-sheet-alert", summary))
            .when_some(details, |this, raw| {
                this.child(
                    v_flex()
                        .gap_2()
                        .items_start()
                        .child(
                            disclosure_button(
                                "eval-sheet-problem-details",
                                if details_open {
                                    copy::HIDE_DETAILS
                                } else {
                                    copy::SHOW_DETAILS
                                },
                                details_open,
                                cx,
                            )
                            .on_click(cx.listener(
                                |sheet, _, _, cx| {
                                    sheet.problem_details_open = !sheet.problem_details_open;
                                    cx.notify();
                                },
                            )),
                        )
                        .when(details_open, |this| {
                            this.child(
                                div()
                                    .id("eval-sheet-problem-raw")
                                    .w_full()
                                    .p_3()
                                    .rounded(theme.radius)
                                    .bg(theme.secondary)
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(raw),
                            )
                        }),
                )
            })
            .when(
                problem.retries() || write_own || switch_button.is_some(),
                |this| {
                    this.child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .children(switch_button)
                            .when(auth_write_primary, |this| {
                                this.child(Self::write_own_button(write_role, cx))
                            })
                            .when(problem.retries(), |this| {
                                this.child(
                                    app_button("eval-sheet-retry", retry_role)
                                        .label(copy::TRY_AGAIN)
                                        .on_click(cx.listener(|sheet, _, window, cx| {
                                            sheet.retry(window, cx);
                                        })),
                                )
                            })
                            .when(write_own && !auth_write_primary, |this| {
                                this.child(Self::write_own_button(write_role, cx))
                            }),
                    )
                },
            )
            .into_any_element()
    }

    /// A draft runs a model on the person's plan, so it waits here for them to ask for it.
    fn render_start(&self, cx: &Context<Self>) -> AnyElement {
        let target = self.drafting_target(cx);
        let line = copy::start_line(target.as_ref().map(|target| {
            (
                target.harness,
                self.catalogs.name(target.harness, target.model.as_str()),
            )
        }));
        v_flex()
            .w_full()
            .py_12()
            .gap_3()
            .items_center()
            .child(text_line("eval-sheet-start", line).text_sm().text_center())
            .child(
                h_flex()
                    .pt_2()
                    .gap_2()
                    .items_center()
                    .child(
                        app_button("eval-sheet-draft", ButtonRole::Primary)
                            .label(copy::DRAFT_CASES)
                            .on_click(cx.listener(|sheet, _, window, cx| sheet.draft(window, cx))),
                    )
                    .child(Self::write_own_button(ButtonRole::Neutral, cx)),
            )
            .into_any_element()
    }

    fn write_own_button(role: ButtonRole, cx: &Context<Self>) -> impl IntoElement {
        app_button("eval-sheet-write-own", role)
            .label(copy::WRITE_YOUR_OWN)
            .on_click(cx.listener(|sheet, _, window, cx| sheet.write_own(window, cx)))
    }

    fn render_loading_state(
        &self,
        label: &'static str,
        shown: String,
        cx: &Context<Self>,
    ) -> AnyElement {
        let elapsed = self.draft_elapsed(cx);
        let target = self.drafting_target(cx);
        let harness = target.as_ref().map(|target| target.harness);
        let model = target.as_ref().map(|target| {
            self.catalogs
                .name(target.harness, target.model.as_str())
                .to_owned()
        });
        let note = self.model.drafting_note(elapsed, harness, model.as_deref());
        let switch_button = note
            .is_some()
            .then(|| self.switch_harness_button(SwitchDrafter::WhileDrafting, cx))
            .flatten();
        let theme = cx.theme();
        v_flex()
            .w_full()
            .py_12()
            .gap_3()
            .items_center()
            .child(
                h_flex()
                    .id("eval-sheet-busy")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(label)
                    .gap_2()
                    .items_center()
                    .child(Spinner::new().small())
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(shown),
                    ),
            )
            .when_some(note, |this, note| {
                this.child(
                    div()
                        .id("eval-sheet-drafting-note")
                        .test_support()
                        .aria_label(note.clone())
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(note),
                )
                .child(
                    h_flex()
                        .pt_2()
                        .gap_2()
                        .items_center()
                        .child(Self::write_own_button(ButtonRole::Neutral, cx))
                        .children(switch_button),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(copy::DRAFT_KEEPS_RUNNING),
                )
            })
            .into_any_element()
    }
    fn remove_button(section: CaseSection, position: usize, cx: &Context<Self>) -> AnyElement {
        icon_button(
            SharedString::from(format!("eval-sheet-remove-{}-{position}", section.index())),
            copy::remove_label(section, position),
            IconName::Close,
            cx,
        )
        .on_click(cx.listener(move |sheet, _, _, cx| sheet.remove_case(section, position, cx)))
        .into_any_element()
    }

    fn field_label(text: &'static str, cx: &Context<Self>) -> AnyElement {
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child(text)
            .into_any_element()
    }

    fn render_trigger_case(
        &self,
        section: CaseSection,
        position: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(fields) = self.fields[section.index()].get(position) else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let busy = self.model.phase == SheetPhase::Saving;
        h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .items_start()
            .when(position > 0, |this| {
                this.border_t_1().border_color(theme.border)
            })
            .child(
                div()
                    .w(gpui::px(20.))
                    .flex_none()
                    .pt_1p5()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{}", position + 1)),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Textarea::new(&fields.prompt)
                        .aria_label(copy::prompt_label(section, position))
                        .appearance(false)
                        .disabled(busy)
                        .w_full(),
                ),
            )
            .child(Self::remove_button(section, position, cx))
            .into_any_element()
    }

    fn render_task_fixtures(
        &self,
        case: &SheetCase,
        position: usize,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let files_summary = copy::files_line(&case.files)?;
        let theme = cx.theme();
        let chips =
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_2()
                .children(case.files.iter().enumerate().map(|(file_index, fixture)| {
                    let open = self.expanded_fixtures.contains(&(position, file_index));
                    disclosure_button(
                        SharedString::from(format!("eval-sheet-file-{position}-{file_index}")),
                        fixture.path.as_str().to_owned(),
                        open,
                        cx,
                    )
                    .on_click(cx.listener(move |sheet, _, _, cx| {
                        sheet.toggle_fixture(position, file_index, cx);
                    }))
                }));
        let previews: Vec<AnyElement> = case
            .files
            .iter()
            .enumerate()
            .filter(|(file_index, _)| self.expanded_fixtures.contains(&(position, *file_index)))
            .map(|(file_index, fixture)| {
                v_flex()
                    .id(SharedString::from(format!(
                        "eval-sheet-file-preview-{position}-{file_index}"
                    )))
                    .test_support()
                    .w_full()
                    .gap_1()
                    .p_2p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(fixture.path.as_str().to_owned()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "eval-sheet-file-preview-body-{position}-{file_index}"
                            )))
                            .w_full()
                            .max_h(gpui::px(160.))
                            .overflow_y_scroll()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(copy::fixture_preview(fixture)),
                    )
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .id(SharedString::from(format!("eval-sheet-files-{position}")))
                .test_support()
                .role(Role::Group)
                .aria_label(files_summary)
                .w_full()
                .gap_1p5()
                .child(Self::field_label(copy::files_heading(case.files.len()), cx))
                .child(chips)
                .children(previews)
                .into_any_element(),
        )
    }

    fn render_task_case(&self, position: usize, cx: &Context<Self>) -> AnyElement {
        let (Some(fields), Some(case)) = (
            self.fields[CaseSection::Tasks.index()].get(position),
            self.model.cases.cases(CaseSection::Tasks).get(position),
        ) else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let busy = self.model.phase == SheetPhase::Saving;
        let passes_when = match (&fields.passes_when, &case.passes_when) {
            (Some(field), _) => Textarea::new(field)
                .aria_label(copy::passes_when_label(position))
                .appearance(true)
                .disabled(busy)
                .w_full()
                .into_any_element(),
            (None, PassesWhen::Kept(kept)) => muted_line(
                SharedString::from(format!("eval-sheet-kept-{position}")),
                kept.clone(),
                cx,
            )
            .into_any_element(),
            (None, _) => div().into_any_element(),
        };
        let empty = self.model.says_passes_when_is_empty(case);
        v_flex()
            .id(SharedString::from(format!("eval-sheet-task-{position}")))
            .test_support()
            .role(Role::Group)
            .aria_label(copy::prompt_label(CaseSection::Tasks, position))
            .gap_3()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.colors.list)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(copy::task_heading(position)),
                    )
                    .child(Self::remove_button(CaseSection::Tasks, position, cx)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(Self::field_label(copy::PROMPT, cx))
                    .child(
                        Textarea::new(&fields.prompt)
                            .aria_label(copy::prompt_label(CaseSection::Tasks, position))
                            .appearance(true)
                            .disabled(busy)
                            .w_full(),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(Self::field_label(copy::PASSES_WHEN, cx))
                    .child(passes_when)
                    .when(empty, |this| {
                        this.child(status_line(
                            SharedString::from(format!("eval-sheet-passes-when-empty-{position}")),
                            copy::PASSES_WHEN_EMPTY,
                            Tone::Error,
                            IconName::TriangleAlert,
                            cx,
                        ))
                    }),
            )
            .children(self.render_task_fixtures(case, position, cx))
            .into_any_element()
    }

    fn render_section_tabs(&self, cx: &Context<Self>) -> AnyElement {
        let tasks_error = self.model.has_missing_passes_when();
        let danger = cx.theme().danger;
        let tabs = CaseSection::ALL.into_iter().fold(
            TabBar::new("eval-sheet-sections")
                .segmented()
                .small()
                .selected_index(self.active_section.index()),
            |bar, section| {
                let count = self.model.cases.filled(section);
                let tab = Tab::new().label(section.tab_label(count)).when(
                    section == CaseSection::Tasks && tasks_error,
                    |tab| {
                        tab.suffix(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .text_color(danger),
                        )
                    },
                );
                bar.child(tab)
            },
        );
        h_flex()
            .child(tabs.on_click(cx.listener(|sheet, index: &usize, _, cx| {
                if let Some(&section) = CaseSection::ALL.get(*index) {
                    sheet.active_section = section;
                    cx.notify();
                }
            })))
            .into_any_element()
    }

    fn render_section(&self, section: CaseSection, cx: &Context<Self>) -> AnyElement {
        let count = self.model.cases.cases(section).len();
        let theme = cx.theme();
        let cases_body = if section == CaseSection::Tasks {
            v_flex()
                .w_full()
                .gap_3()
                .children((0..count).map(|position| self.render_task_case(position, cx)))
                .into_any_element()
        } else if count > 0 {
            v_flex()
                .w_full()
                .overflow_hidden()
                .rounded(theme.radius_lg)
                .border_1()
                .border_color(theme.border)
                .bg(theme.colors.list)
                .children(
                    (0..count).map(|position| self.render_trigger_case(section, position, cx)),
                )
                .into_any_element()
        } else {
            div().into_any_element()
        };
        v_flex()
            .id(SharedString::from(format!(
                "eval-sheet-section-{}",
                section.index()
            )))
            .test_support()
            .role(Role::Group)
            .aria_label(self.model.section_label(section))
            .gap_2p5()
            .child(muted_line(
                SharedString::from(format!("eval-sheet-hint-{}", section.index())),
                section.hint(&self.model.name),
                cx,
            ))
            .child(cases_body)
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
        let centered_loading = (!model.shows_cases() && model.problem.is_none())
            .then_some(busy.as_ref())
            .flatten()
            .map(|(label, shown)| self.render_loading_state(label, shown.clone(), cx));
        let inline_busy = model
            .shows_cases()
            .then_some(busy)
            .flatten()
            .map(|(label, shown)| {
                ticking_busy_line("eval-sheet-busy", label, shown, cx).into_any_element()
            });
        v_flex()
            .id("eval-sheet")
            .test_support()
            .track_focus(&self.focus)
            .role(Role::Group)
            .aria_label(copy::title(&model.name))
            // Tab and Shift-Tab move through the list instead of indenting a field, so the
            // keyboard goes case by case, section by section, then to the footer.
            .map(tab_moves_focus)
            .w_full()
            .gap_4()
            .children(
                model
                    .subtitle()
                    .map(|subtitle| muted_line("eval-sheet-subtitle", subtitle, cx)),
            )
            .when(model.phase == SheetPhase::Start, |this| {
                this.child(self.render_start(cx))
            })
            .children(centered_loading)
            .children(inline_busy)
            .children(
                model
                    .problem
                    .as_ref()
                    .map(|problem| self.render_problem(problem, cx)),
            )
            .when(model.shows_cases(), |this| {
                this.child(self.render_section_tabs(cx))
                    .child(self.render_section(self.active_section, cx))
            })
    }
}
