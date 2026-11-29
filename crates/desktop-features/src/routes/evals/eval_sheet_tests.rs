//! The Add eval sheet: its state and words (pure), and the sheet over the Evals page with a fake
//! drafter, so no Claude Code ever runs.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::eval_sheet::{
    CaseTab, DRAFTED, DRAFTING, OWN_GRADERS, PassesWhen, READING, SheetCases, SheetModel,
    SheetPhase, SheetProblem, draft_failed, passes_when_label, prompt_label, read_failed,
    remove_label, save_failed, save_label, saving_makes, title,
};
use super::eval_sheet_view::SheetSource;
use super::evals_view::EvalsView;
use crate::actions::ShowEvals;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{root_shell_window, settle};
use desktop_app::eval_drafts::{DraftResult, EvalDrafter, EvalDrafts};
use desktop_ui::rendered_node;
use domain::eval_suite::{CaseId, EvalSuite};
use domain::eval_suite_reader::{DraftCase, DraftKind, SuiteFile, read_suite, suite_files};
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_overview::{EvalOverview, UntestedSkill};
use gpui::{App, Entity, Task, VisualTestContext};

fn draft(prompt: &str, kind: DraftKind) -> DraftCase {
    DraftCase {
        id: None,
        prompt: prompt.to_owned(),
        kind,
    }
}

fn task(prompt: &str, passes_when: &str) -> DraftCase {
    draft(
        prompt,
        DraftKind::Task {
            passes_when: Some(passes_when.to_owned()),
        },
    )
}

/// Two should, one shouldn't, one task.
fn drafted() -> Vec<DraftCase> {
    vec![
        draft("Review this diff", DraftKind::ShouldLoad),
        draft("Check my staged change", DraftKind::ShouldLoad),
        draft("Write a haiku", DraftKind::ShouldNotLoad),
        task("Review notes.md", "findings.md lists a finding"),
    ]
}

fn drafted_sheet() -> SheetModel {
    let mut sheet = SheetModel::new("code-review", 2);
    assert!(sheet.read(Ok(None)), "no suite: the sheet drafts");
    sheet.drafted(Ok(drafted()));
    sheet
}

fn case_id(id: &str) -> CaseId {
    CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

/// A skill whose `evals/` holds `drafts`, written the way Save writes them, plus a task with
/// graders of its own.
fn suite_files_of(drafts: &[DraftCase]) -> Vec<(String, Vec<u8>)> {
    let mut files = suite_files(&[], drafts).unwrap_or_else(|error| panic!("{error:?}"));
    files.push((
        "evals/writes-a-file/prompt.md".to_owned(),
        b"Write poem.md\n".to_vec(),
    ));
    files.push((
        "evals/writes-a-file/graders/exists.md".to_owned(),
        b"---\ntype: file_exists\npath: poem.md\n---\n".to_vec(),
    ));
    files.push(("SKILL.md".to_owned(), b"# Code review\n".to_vec()));
    files
}

fn suite_of(files: &[(String, Vec<u8>)]) -> EvalSuite {
    let inputs: Vec<SuiteFile<'_>> = files
        .iter()
        .map(|(path, bytes)| SuiteFile {
            relative_path: path,
            content: bytes,
        })
        .collect();
    read_suite(&inputs)
        .unwrap_or_else(|error| panic!("{error:?}"))
        .unwrap_or_else(|| panic!("the files hold a suite"))
}

#[test]
fn the_sheet_s_words() {
    assert_eq!(title("frontend-design"), "Eval for frontend-design");
    assert_eq!(save_label(13), "Save 13 cases");
    assert_eq!(save_label(1), "Save 1 case");
    assert_eq!(save_label(0), "Save");
    assert_eq!(saving_makes(3), "Saving makes v3");
    assert_eq!(remove_label(0), "Remove case 1");
    assert_eq!(prompt_label(CaseTab::Should, 1), "Case 2");
    assert_eq!(prompt_label(CaseTab::Tasks, 0), "Task 1 prompt");
    assert_eq!(passes_when_label(2), "Task 3 passes when");
    assert_eq!(
        draft_failed("the claude command isn't installed"),
        "Couldn't draft cases: the claude command isn't installed. Write your own in the tabs below."
    );
    assert_eq!(
        read_failed("the Library is not open."),
        "Couldn't read this skill: the Library is not open."
    );
    assert_eq!(
        save_failed("the head moved"),
        "Couldn't save the eval: the head moved."
    );
    assert_eq!(
        [
            CaseTab::Should.grader(),
            CaseTab::ShouldNot.grader(),
            CaseTab::Tasks.grader()
        ],
        [
            Some("Grader: the skill loads."),
            Some("Grader: the skill doesn't load."),
            None
        ]
    );
    assert_eq!(
        [CaseTab::Should.add_label(), CaseTab::Tasks.add_label()],
        ["Add a case", "Add a task"]
    );
}

/// A draft fills each tab with its kind, in the order drafted, and says it was drafted.
#[test]
fn a_draft_fills_the_tabs_by_kind() {
    let sheet = drafted_sheet();
    assert_eq!(sheet.phase, SheetPhase::Editing);
    assert_eq!(sheet.problem, None);
    assert_eq!(sheet.subtitle(), Some(DRAFTED));
    assert_eq!(sheet.busy(), None);
    assert_eq!(
        CaseTab::ALL.map(|tab| sheet.tab_label(tab)),
        ["Should trigger · 2", "Shouldn't trigger · 1", "Tasks · 1"]
    );
    let prompts = |tab| -> Vec<String> {
        sheet
            .cases
            .cases(tab)
            .iter()
            .map(|case| case.prompt.clone())
            .collect()
    };
    assert_eq!(
        prompts(CaseTab::Should),
        ["Review this diff", "Check my staged change"]
    );
    assert_eq!(
        sheet.cases.cases(CaseTab::Tasks)[0].passes_when,
        PassesWhen::Sentence("findings.md lists a finding".to_owned())
    );
    assert_eq!(sheet.next_version, 3);
    assert_eq!(sheet.save_count(), 4);
    assert!(sheet.can_save());
}

/// Reading, then drafting, show one busy line each and no tabs or Save.
#[test]
fn reading_and_drafting_show_a_busy_line_and_no_save() {
    let mut sheet = SheetModel::new("code-review", 1);
    assert_eq!(sheet.busy(), Some(READING));
    assert!(!sheet.shows_cases());
    assert!(sheet.read(Ok(None)));
    assert_eq!(sheet.phase, SheetPhase::Drafting);
    assert_eq!(sheet.busy(), Some(DRAFTING));
    assert!(!sheet.shows_cases());
    assert!(!sheet.can_save());
    assert_eq!(sheet.subtitle(), None);
}

/// Adding, editing and removing change what Save writes; an empty case never counts.
#[test]
fn add_edit_and_remove_change_the_count() {
    let mut sheet = drafted_sheet();
    let added = sheet.cases.add(CaseTab::ShouldNot);
    assert_eq!(added, 1);
    assert_eq!(sheet.tab_label(CaseTab::ShouldNot), "Shouldn't trigger · 1");
    assert_eq!(sheet.save_count(), 4, "an empty case isn't saved");
    sheet
        .cases
        .set_prompt(CaseTab::ShouldNot, added, "  Fix CSS  ");
    assert_eq!(sheet.save_count(), 5);
    sheet.cases.remove(CaseTab::Should, 0);
    assert_eq!(sheet.tab_label(CaseTab::Should), "Should trigger · 1");
    assert_eq!(
        sheet.cases.cases(CaseTab::Should)[0].prompt,
        "Check my staged change"
    );
    sheet.cases.remove(CaseTab::Should, 9);
    assert_eq!(sheet.save_count(), 4, "removing past the end does nothing");
    sheet.cases.set_passes_when(0, "The reply names notes.md");
    assert_eq!(
        sheet.cases.cases(CaseTab::Tasks)[0].passes_when,
        PassesWhen::Sentence("The reply names notes.md".to_owned())
    );
}

/// Save is off with nothing to write, and while a save is in flight.
#[test]
fn save_is_disabled_at_zero_cases_and_while_saving() {
    let mut sheet = drafted_sheet();
    for tab in CaseTab::ALL {
        while !sheet.cases.cases(tab).is_empty() {
            sheet.cases.remove(tab, 0);
        }
    }
    sheet.cases.add(CaseTab::Should);
    assert_eq!(sheet.save_count(), 0);
    assert!(!sheet.can_save());
    assert_eq!(sheet.tab_label(CaseTab::Should), "Should trigger");
    sheet.cases.set_prompt(CaseTab::Should, 0, "Review this");
    assert!(sheet.can_save());
    sheet.saving();
    assert!(!sheet.can_save());
    sheet.save_failed(save_failed("the head moved"));
    assert_eq!(
        sheet.problem.as_ref().map(SheetProblem::message).as_deref(),
        Some("Couldn't save the eval: the head moved.")
    );
    assert!(!sheet.problem.as_ref().is_some_and(SheetProblem::retries));
    assert_eq!(sheet.save_count(), 1, "the edits stay");
    assert!(sheet.can_save());
}

/// Save writes exactly the cases with a prompt, trimmed, trigger cases first; a task with no
/// sentence passes when the reply says something.
#[test]
fn save_builds_the_exact_draft_list() {
    let mut sheet = drafted_sheet();
    sheet.cases.set_prompt(CaseTab::Should, 1, "  ");
    let added = sheet.cases.add(CaseTab::Tasks);
    sheet
        .cases
        .set_prompt(CaseTab::Tasks, added, "Summarise main.py");
    sheet.cases.set_passes_when(added, "   ");
    assert_eq!(
        sheet.cases.drafts(),
        [
            draft("Review this diff", DraftKind::ShouldLoad),
            draft("Write a haiku", DraftKind::ShouldNotLoad),
            task("Review notes.md", "findings.md lists a finding"),
            draft("Summarise main.py", DraftKind::Task { passes_when: None }),
        ]
    );
}

/// A skill with cases opens them, each with its id, so Save keeps its files; Save waits for a
/// change, and a saved task's graders show read-only.
#[test]
fn edit_mode_keeps_each_case_s_id() {
    let files = suite_files_of(&drafted());
    let suite = suite_of(&files);
    let mut sheet = SheetModel::new("code-review", 4);
    assert!(!sheet.read(Ok(Some(&suite))), "cases: no draft");
    assert_eq!(sheet.phase, SheetPhase::Editing);
    assert_eq!(sheet.subtitle(), None, "nothing was drafted");
    assert_eq!(
        CaseTab::ALL.map(|tab| sheet.tab_label(tab)),
        ["Should trigger · 2", "Shouldn't trigger · 1", "Tasks · 2"]
    );
    let tasks = sheet.cases.cases(CaseTab::Tasks);
    assert_eq!(
        tasks
            .iter()
            .map(|case| (case.prompt.as_str(), case.passes_when.clone()))
            .collect::<Vec<_>>(),
        [
            (
                "Review notes.md",
                PassesWhen::Kept("findings.md lists a finding".to_owned())
            ),
            ("Write poem.md", PassesWhen::Kept(OWN_GRADERS.to_owned())),
        ]
    );
    assert!(!sheet.can_save(), "nothing changed yet");
    sheet.cases.set_passes_when(0, "ignored");
    assert!(!sheet.can_save(), "a saved task's graders stay as written");
    sheet
        .cases
        .set_prompt(CaseTab::Tasks, 1, "Write poem.md as a haiku");
    assert!(sheet.can_save());
    let drafts = sheet.cases.drafts();
    assert!(drafts.iter().all(|draft| draft.id.is_some()), "{drafts:?}");
    assert_eq!(
        drafts.last(),
        Some(&DraftCase {
            id: Some(case_id("writes-a-file")),
            prompt: "Write poem.md as a haiku".to_owned(),
            kind: DraftKind::Task { passes_when: None },
        })
    );
    // Written back, the case with its own graders keeps them byte for byte.
    let inputs: Vec<SuiteFile<'_>> = files
        .iter()
        .map(|(path, bytes)| SuiteFile {
            relative_path: path,
            content: bytes,
        })
        .collect();
    let saved = suite_files(&inputs, &drafts).unwrap_or_else(|error| panic!("{error:?}"));
    assert!(saved.contains(&(
        "evals/writes-a-file/graders/exists.md".to_owned(),
        b"---\ntype: file_exists\npath: poem.md\n---\n".to_vec()
    )));
}

/// A failed draft says why and leaves the tabs to fill by hand, starting from one empty case;
/// drafting again keeps what was written.
#[test]
fn a_failed_draft_keeps_the_tabs_editable() {
    let mut sheet = SheetModel::new("code-review", 1);
    assert!(sheet.read(Ok(None)));
    sheet.drafted(Err("the claude command isn't installed".to_owned()));
    assert_eq!(sheet.phase, SheetPhase::Editing);
    assert!(sheet.shows_cases());
    assert_eq!(
        sheet.problem.as_ref().map(SheetProblem::message).as_deref(),
        Some(
            "Couldn't draft cases: the claude command isn't installed. Write your own in the tabs below."
        )
    );
    assert!(sheet.problem.as_ref().is_some_and(SheetProblem::retries));
    assert_eq!(sheet.subtitle(), None);
    assert_eq!(sheet.cases.cases(CaseTab::Should).len(), 1);
    assert!(!sheet.can_save());
    sheet
        .cases
        .set_prompt(CaseTab::Should, 0, "Review my change");
    assert!(sheet.can_save());
    sheet.draft_again();
    assert_eq!(sheet.busy(), Some(DRAFTING));
    sheet.drafted(Ok(drafted()));
    assert_eq!(sheet.problem, None);
    assert_eq!(
        sheet
            .cases
            .cases(CaseTab::Should)
            .iter()
            .map(|case| case.prompt.as_str())
            .collect::<Vec<_>>(),
        [
            "Review my change",
            "Review this diff",
            "Check my staged change"
        ]
    );
}

/// A skill that can't be read offers Try again and nothing to edit.
#[test]
fn a_failed_read_offers_try_again_and_no_cases() {
    let mut sheet = SheetModel::new("code-review", 1);
    assert!(!sheet.read(Err("the Library is not open".to_owned())));
    assert_eq!(
        sheet.problem.as_ref().map(SheetProblem::message).as_deref(),
        Some("Couldn't read this skill: the Library is not open.")
    );
    assert!(sheet.problem.as_ref().is_some_and(SheetProblem::retries));
    assert!(!sheet.shows_cases());
    assert_eq!(sheet.busy(), None);
}

#[test]
fn drafted_cases_keep_their_kinds() {
    let cases = SheetCases::drafted(&drafted());
    assert_eq!(cases.drafts(), drafted());
}

/// Drafts by answering `answer`, recording what it was asked.
struct FakeDrafter {
    answer: DraftResult,
    asked: Rc<RefCell<Vec<(String, String)>>>,
}

impl EvalDrafter for FakeDrafter {
    fn draft(
        &self,
        name: String,
        description: String,
        _: Arc<AtomicBool>,
        _: &App,
    ) -> Task<DraftResult> {
        self.asked.borrow_mut().push((name, description));
        Task::ready(self.answer.clone())
    }
}

fn install_drafter(
    answer: DraftResult,
    cx: &mut VisualTestContext,
) -> Rc<RefCell<Vec<(String, String)>>> {
    let asked = Rc::new(RefCell::new(Vec::new()));
    let drafter = FakeDrafter {
        answer,
        asked: Rc::clone(&asked),
    };
    cx.update(|_, cx| cx.set_global(EvalDrafts::new(Rc::new(drafter))));
    asked
}

fn resource(name: &str) -> ResourceId {
    ResourceId::try_new(name).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

/// One skill without an eval, at v1.
fn untested_overview() -> EvalOverview {
    EvalOverview {
        skills: Vec::new(),
        untested: vec![UntestedSkill {
            resource_id: resource("code-review"),
            name: "code-review".to_owned(),
            head: Some((
                RevisionId::try_new(format!("sha256:{}", "a".repeat(64)))
                    .unwrap_or_else(|error| panic!("{error:?}")),
                1,
            )),
        }],
        trial_stats: engine::eval_estimate::TrialStats::default(),
        context: engine::eval_reuse::RunContext::default(),
    }
}

/// The Evals page showing `overview`, with the sheet open on code-review. The window has no
/// Library, so the sheet's own read fails; `source` stands in for it.
fn open_sheet(
    shell: &Entity<KitlingDesktop>,
    source: SheetSource,
    cx: &mut VisualTestContext,
) -> (Entity<EvalsView>, Entity<super::eval_sheet_view::EvalSheet>) {
    shell.update_in(cx, |shell, window, cx| {
        shell.show_evals(&ShowEvals, window, cx);
    });
    settle(cx);
    let view = shell.read_with(cx, |shell, _| {
        shell
            .evals_view
            .clone()
            .unwrap_or_else(|| panic!("visiting Evals builds its view"))
    });
    view.update(cx, |view, cx| {
        view.show_overview_for_test(untested_overview(), 0, cx);
    });
    settle(cx);
    view.update_in(cx, |view, window, cx| {
        view.open_sheet(&resource("code-review"), window, cx);
    });
    settle(cx);
    let sheet = view.read_with(cx, |view, _| {
        view.sheet()
            .cloned()
            .unwrap_or_else(|| panic!("the sheet opened"))
    });
    sheet.update_in(cx, |sheet, window, cx| {
        sheet.receive_source(Ok(source), window, cx);
    });
    settle(cx);
    (view, sheet)
}

fn source() -> SheetSource {
    SheetSource::for_test(
        "Reviews a diff for bugs before it is merged.",
        vec![("SKILL.md".to_owned(), b"# Code review\n".to_vec())],
    )
}

/// The picker's skill opens a sheet that drafts from its description and shows the drafted
/// cases, each with its own remove button.
#[gpui::test]
fn the_sheet_drafts_from_the_description(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    let asked = install_drafter(Ok(drafted()), cx);
    let (_, sheet) = open_sheet(&shell, source(), cx);
    assert_eq!(
        *asked.borrow(),
        [(
            "code-review".to_owned(),
            "Reviews a diff for bugs before it is merged.".to_owned()
        )]
    );
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.model.save_count()), 4);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-panel").label(),
            Some("Should trigger · 2")
        );
        assert_eq!(
            rendered_node(window, "eval-sheet-remove-0-1").label(),
            Some(remove_label(1).as_str())
        );
    });
    let remove = cx.update(|window, _| rendered_node(window, "eval-sheet-remove-0-0"));
    cx.simulate_click(remove.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.model.tab_label(CaseTab::Should)),
        "Should trigger · 1"
    );
}

/// A failed draft shows its alert with Try again over tabs still to fill by hand.
#[gpui::test]
fn a_failed_draft_shows_its_alert_over_editable_tabs(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(Err("the claude command isn't installed".to_owned()), cx);
    let (_, sheet) = open_sheet(&shell, source(), cx);
    let message = sheet.read_with(cx, |sheet, _| {
        sheet.model.problem.as_ref().map(SheetProblem::message)
    });
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-problem").label(),
            message.as_deref()
        );
        assert_eq!(
            rendered_node(window, "eval-sheet-retry").label(),
            Some("Try again")
        );
        assert_eq!(
            rendered_node(window, "eval-sheet-remove-0-0").label(),
            Some("Remove case 1"),
            "one empty case to start from"
        );
    });
}

/// Save without an open Library keeps the sheet open with its edits and says why.
#[gpui::test]
fn a_save_that_can_t_start_keeps_the_sheet_and_its_edits(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(Ok(drafted()), cx);
    let (view, sheet) = open_sheet(&shell, source(), cx);
    sheet.update(cx, super::eval_sheet_view::EvalSheet::save);
    settle(cx);
    let (problem, count) = sheet.read_with(cx, |sheet, _| {
        (
            sheet.model.problem.as_ref().map(SheetProblem::message),
            sheet.model.save_count(),
        )
    });
    assert!(
        problem
            .as_deref()
            .is_some_and(|problem| problem.starts_with("Kitling couldn't make that change.")),
        "{problem:?}"
    );
    assert_eq!(count, 4);
    assert!(
        view.read_with(cx, |view, _| view.sheet().is_some()),
        "still open"
    );
}

fn eval_setup(
    models: &[(domain::harness::HarnessId, &str)],
) -> runtime::preferences::eval_setup::EvalSetup {
    use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
    let model = |name: &str| EvalModel::new(name).unwrap_or_else(|error| panic!("{error}"));
    EvalSetup::new(
        models
            .iter()
            .map(|(harness, name)| (*harness, model(name)))
            .collect(),
        model("haiku"),
    )
    .unwrap_or_else(|error| panic!("{error}"))
}

fn pins_of(files: &[(String, Vec<u8>)]) -> domain::eval_suite::ModelPins {
    read_suite(
        &files
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content,
            })
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|error| panic!("{error}"))
    .unwrap_or_else(|| panic!("the saved files hold an eval"))
    .pins()
    .clone()
}

/// The sheet's models start from the eval's own, adding Set up evals' model for each set-up
/// harness it names none for; Save writes exactly the ticked rows, and the footer reads the
/// quick check of the sheet's cases on them.
#[test]
fn the_sheet_s_models_start_from_the_eval_s_and_save_exactly_the_ticked() {
    use super::eval_sheet::SheetModels;
    use domain::harness::HarnessId::{ClaudeCode, Codex};
    let setup = eval_setup(&[(ClaudeCode, "sonnet"), (Codex, "gpt-5-codex")]);
    let head = vec![(
        "evals/config.toml".to_owned(),
        b"[models]\ncodex = \"o3\"\n".to_vec(),
    )];
    let mut pins = domain::eval_suite::ModelPins::default();
    pins.pin(Codex, "o3");
    let mut models = SheetModels::new(setup.models(), &pins);
    let rows: Vec<_> = models
        .rows
        .iter()
        .map(|row| (row.harness, row.ticked, row.model.as_str()))
        .collect();
    assert_eq!(rows, [(ClaudeCode, true, "sonnet"), (Codex, true, "o3")]);
    assert!(!models.changed());
    let drafts = [draft("Review this diff", DraftKind::ShouldLoad)];
    let chosen = models
        .chosen()
        .unwrap_or_else(|problems| panic!("{problems:?}"));
    let files = super::eval_sheet_view::saved_files(&head, &drafts, &chosen)
        .unwrap_or_else(|error| panic!("{error}"));
    let saved = pins_of(&files);
    assert_eq!(saved.model_for(ClaudeCode), Some("sonnet"));
    assert_eq!(
        saved.model_for(Codex),
        Some("o3"),
        "the eval's own model is kept"
    );

    let shapes = drafted_sheet().cases.shapes(None);
    let resource_id = resource("code-review");
    let stats = engine::eval_estimate::TrialStats::default();
    assert_eq!(
        models.footer_line(&shapes, &stats, &resource_id).as_deref(),
        Some("8 trials · about 6–9 min · Claude Code, sonnet · Codex, o3")
    );
    models.toggle(Codex, false);
    models.set_model(ClaudeCode, "opus");
    assert!(models.changed());
    assert_eq!(
        models.footer_line(&shapes, &stats, &resource_id).as_deref(),
        Some("4 trials · about 3–5 min · Claude Code, opus")
    );
    let chosen = models
        .chosen()
        .unwrap_or_else(|problems| panic!("{problems:?}"));
    let files = super::eval_sheet_view::saved_files(&head, &drafts, &chosen)
        .unwrap_or_else(|error| panic!("{error}"));
    let saved = pins_of(&files);
    assert_eq!(saved.model_for(ClaudeCode), Some("opus"));
    assert_eq!(
        saved.model_for(Codex),
        None,
        "an unticked harness is dropped"
    );

    models.set_model(ClaudeCode, "");
    let messages = |models: &SheetModels| {
        models
            .chosen()
            .err()
            .unwrap_or_default()
            .iter()
            .map(super::eval_setup::SetupProblem::message)
            .collect::<Vec<_>>()
    };
    assert_eq!(messages(&models), ["Type a model ID."]);
    models.toggle(ClaudeCode, false);
    assert_eq!(
        messages(&models),
        ["Choose an AI harness for evals to run in."]
    );
    assert_eq!(
        models.footer_line(&shapes, &stats, &resource_id),
        None,
        "nothing ticked, no estimate"
    );
}

/// Change opens the model editor; a changed model and an unticked harness are what Save
/// writes into `evals/config.toml`, and an eval whose models alone changed can be saved.
#[gpui::test]
fn the_sheet_saves_the_models_changed_in_it(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId::{ClaudeCode, Codex};
    let (shell, cx) = root_shell_window(cx);
    install_drafter(Ok(drafted()), cx);
    cx.update(|_, cx| {
        drop(desktop_app::preference_writer::set_eval_setup_with(
            eval_setup(&[(ClaudeCode, "sonnet"), (Codex, "gpt-5-codex")]),
            cx,
            |_| Ok(()),
        ));
    });
    let mut files = suite_files_of(&drafted());
    files.push((
        "evals/config.toml".to_owned(),
        b"[models]\nclaude-code = \"sonnet\"\ncodex = \"gpt-5-codex\"\n".to_vec(),
    ));
    let (_, sheet) = open_sheet(
        &shell,
        SheetSource::for_test("Reviews a diff for bugs before it is merged.", files),
        cx,
    );
    assert!(
        sheet.read_with(cx, |sheet, _| !sheet.model.can_save()),
        "nothing changed yet"
    );
    let line = cx.update(|window, _| {
        rendered_node(window, "eval-sheet-runs-on")
            .label()
            .map(str::to_owned)
    });
    assert!(
        line.as_deref()
            .is_some_and(|line| line.ends_with("· Claude Code, sonnet · Codex, gpt-5-codex")),
        "{line:?}"
    );
    let change = cx.update(|window, _| rendered_node(window, "eval-sheet-change-models"));
    cx.simulate_click(change.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    cx.simulate_keystrokes("cmd-a");
    cx.simulate_input("opus");
    settle(cx);
    let codex = cx.update(|window, _| rendered_node(window, "eval-sheet-model-tick-codex"));
    cx.simulate_click(codex.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    let (can_save, saved) = sheet.read_with(cx, |sheet, _| {
        (sheet.model.can_save(), sheet.files_to_save())
    });
    assert!(can_save, "a change to the models alone is saved");
    let saved = saved
        .unwrap_or_else(|| panic!("the head was read"))
        .unwrap_or_else(|error| panic!("{error}"));
    let config = saved
        .iter()
        .find(|(path, _)| path == "evals/config.toml")
        .map(|(_, content)| String::from_utf8_lossy(content).into_owned());
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-models").label(),
            Some("This eval runs on")
        );
        assert!(
            gpui_base::test_support::find(window, &[], &"eval-sheet-save".into()).is_some(),
            "Save stays in the footer under the editor"
        );
    });
    assert_eq!(
        config.as_deref(),
        Some("[models]\nclaude-code = \"opus\"\n")
    );
}
