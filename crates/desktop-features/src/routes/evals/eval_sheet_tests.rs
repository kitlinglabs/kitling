//! The Add eval sheet: its state and words (pure), and the sheet over the Evals page with a fake
//! drafter, so no Claude Code ever runs.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::eval_sheet::{
    CaseSection, DRAFTED, DRAFTING, OWN_GRADERS, PASSES_WHEN_EMPTY, PassesWhen, READING,
    SheetCases, SheetModel, SheetPhase, SheetProblem, TAKING_LONGER, WRITE_YOUR_OWN, draft_failed,
    drafting_line, drafting_note, files_line, passes_when_label, prompt_label, read_failed,
    remove_label, save_failed, saving_makes, start_line, title,
};
use super::eval_sheet_view::SheetSource;
use super::evals_presenters::tests::{case_id, resource, revision};
use super::evals_view::EvalsView;
use crate::actions::ShowEvals;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{root_shell_window, settle};
use desktop_app::eval_drafts::{DraftResult, EvalDrafter, EvalDrafts};
use desktop_ui::rendered_node;
use domain::eval_drafting::{DraftSource, SkillInvocation};
use domain::eval_suite::{CaseFixture, EvalSuite, WorkspacePath};
use domain::eval_suite_reader::{DraftCase, DraftKind, SuiteFile, read_suite, suite_files};
use engine::eval_overview::{EvalOverview, UntestedSkill};
use gpui::{App, AppContext as _, Entity, Task, VisualTestContext};

fn draft(prompt: &str, kind: DraftKind) -> DraftCase {
    DraftCase {
        id: None,
        prompt: prompt.to_owned(),
        kind,
    }
}

fn fixture(path: &str, content: &str) -> CaseFixture {
    CaseFixture {
        path: WorkspacePath::try_new(path).unwrap_or_else(|error| panic!("{error}")),
        content: content.as_bytes().to_vec(),
    }
}

fn task(prompt: &str, passes_when: &str) -> DraftCase {
    draft(
        prompt,
        DraftKind::Task {
            passes_when: Some(passes_when.to_owned()),
            fixtures: vec![fixture("notes.md", "# Notes\n")],
            checks: Vec::new(),
        },
    )
}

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
    assert!(sheet.read(Ok(None)), "no suite: the sheet offers a draft");
    sheet.draft_again();
    sheet.drafted(Ok(drafted()));
    sheet
}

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

fn prompts(sheet: &SheetModel, section: CaseSection) -> Vec<String> {
    sheet
        .cases
        .cases(section)
        .iter()
        .map(|case| case.prompt.clone())
        .collect()
}

#[test]
fn the_sheet_s_words() {
    assert_eq!(title("frontend-design"), "Eval for frontend-design");
    assert_eq!(saving_makes(1, 3), "1 case, saves as skill v3");
    assert_eq!(saving_makes(13, 2), "13 cases, saves as skill v2");
    assert_eq!(
        CaseSection::ALL.map(|section| section.tab_label(2)),
        ["Should trigger (2)", "Shouldn't trigger (2)", "Tasks (2)"]
    );
    assert_eq!(
        CaseSection::ALL.map(|section| section.hint("agent-browser")),
        [
            "Prompts where the AI should use agent-browser.",
            "Prompts where the AI should not use agent-browser.",
            "End-to-end tasks run with agent-browser and graded on the result."
        ]
    );
    let auth = SheetProblem::Draft(
        "Codex failed (exit code 1): 2026-12-17T08:37:00Z ERROR codex_login::auth::manager: Failed to refresh token: Your access token could not be refreshed. Please log out and sign in again.\nHTTP error: 401 Unauthorized"
            .to_owned(),
    );
    assert!(auth.is_auth_failure());
    let (summary, details) = auth.summary_and_details();
    assert_eq!(
        summary,
        "Codex needs you to sign in again before it can draft cases."
    );
    assert!(details.is_some());
    assert_eq!(
        CaseSection::ALL.map(|section| remove_label(section, 1)),
        [
            "Remove should-load case 2",
            "Remove shouldn't-load case 2",
            "Remove task 2"
        ]
    );
    assert_eq!(
        CaseSection::ALL.map(|section| prompt_label(section, 0)),
        [
            "Should-load case 1",
            "Shouldn't-load case 1",
            "Task 1 prompt"
        ]
    );
    assert_eq!(passes_when_label(2), "Task 3 passes when");
    assert_eq!(
        draft_failed("Claude Code didn't answer within 3 minutes"),
        "Couldn't draft cases: Claude Code didn't answer within 3 minutes."
    );
    assert_eq!(
        read_failed("the Library is not open."),
        "Couldn't read this skill: the Library is not open."
    );
    assert_eq!(
        save_failed("the head moved"),
        "Couldn't save the eval: the head moved."
    );
    // Section names are the grader: no separate "Grader:" line.
    assert_eq!(
        CaseSection::ALL.map(CaseSection::name),
        ["Should load the skill", "Shouldn't load it", "Tasks"]
    );
    assert_eq!(CaseSection::Should.label(5), "Should load the skill, 5");
    assert_eq!(
        CaseSection::ALL.map(CaseSection::add_label),
        ["Add a case", "Add a case", "Add a task"]
    );
    assert_eq!(
        CaseSection::ALL.map(CaseSection::add_accessible_label),
        [
            "Add a case that should load the skill",
            "Add a case that shouldn't load it",
            "Add a task"
        ]
    );
    assert_eq!(
        files_line(&[fixture("changes.patch", ""), fixture("notes.md", "")]).as_deref(),
        Some("changes.patch, notes.md")
    );
    assert_eq!(files_line(&[]), None);
}

#[test]
fn the_start_says_what_would_draft_and_on_whose_login() {
    assert_eq!(
        start_line(Some((domain::harness::HarnessId::ClaudeCode, "Haiku 5.5"))),
        "Claude Code (Haiku 5.5) will draft the cases from SKILL.md, on your own login and plan."
    );
    assert_eq!(
        start_line(None),
        "Your harness will draft the cases from SKILL.md, on your own login and plan."
    );
}

#[test]
fn drafting_says_how_long_it_has_taken() {
    assert_eq!(
        drafting_line(Duration::from_secs(4)),
        "Drafting cases from SKILL.md"
    );
    assert_eq!(
        drafting_line(Duration::from_secs(24)),
        "Drafting cases from SKILL.md (0:24)"
    );
    assert_eq!(
        drafting_line(Duration::from_secs(72)),
        "Drafting cases from SKILL.md (1:12)"
    );
    assert_eq!(
        drafting_note(
            Duration::from_secs(24),
            Some(domain::harness::HarnessId::ClaudeCode),
            Some("Haiku 5.5")
        ),
        "Usually under a minute, on Claude Code (Haiku 5.5)."
    );
    assert_eq!(
        drafting_note(Duration::from_secs(24), None, None),
        "Usually under a minute."
    );
    assert_eq!(
        drafting_note(
            Duration::from_secs(60),
            Some(domain::harness::HarnessId::ClaudeCode),
            Some("haiku")
        ),
        TAKING_LONGER
    );
}

#[test]
fn a_draft_fills_the_sections_by_kind() {
    let sheet = drafted_sheet();
    assert_eq!(sheet.phase, SheetPhase::Editing);
    assert_eq!(sheet.problem, None);
    assert_eq!(sheet.subtitle(), Some(DRAFTED));
    assert_eq!(sheet.busy(Duration::ZERO), None);
    assert_eq!(
        CaseSection::ALL.map(|section| sheet.section_label(section)),
        [
            "Should load the skill, 2",
            "Shouldn't load it, 1",
            "Tasks, 1"
        ]
    );
    assert_eq!(
        prompts(&sheet, CaseSection::Should),
        ["Review this diff", "Check my staged change"]
    );
    let task = &sheet.cases.cases(CaseSection::Tasks)[0];
    assert_eq!(
        task.passes_when,
        PassesWhen::Sentence("findings.md lists a finding".to_owned())
    );
    assert_eq!(task.files, [fixture("notes.md", "# Notes\n")]);
    assert_eq!(sheet.next_version, 3);
    assert_eq!(sheet.save_count(), 4);
    assert!(sheet.can_save());
}

#[test]
fn reading_and_drafting_show_a_busy_line_and_no_save() {
    let mut sheet = SheetModel::new("code-review", 1);
    assert_eq!(sheet.busy(Duration::ZERO).as_deref(), Some(READING));
    assert!(!sheet.shows_cases());
    assert!(sheet.read(Ok(None)));
    sheet.draft_again();
    assert_eq!(sheet.phase, SheetPhase::Drafting);
    assert_eq!(
        sheet.busy(Duration::from_secs(24)).as_deref(),
        Some("Drafting cases from SKILL.md (0:24)")
    );
    assert_eq!(
        sheet
            .drafting_note(
                Duration::from_secs(24),
                Some(domain::harness::HarnessId::ClaudeCode),
                Some("haiku")
            )
            .as_deref(),
        Some("Usually under a minute, on Claude Code (haiku).")
    );
    assert!(sheet.offers_write_own());
    assert!(!sheet.shows_cases());
    assert!(!sheet.can_save());
    assert_eq!(sheet.subtitle(), None);
}

#[test]
fn cases_written_while_drafting_stay_when_the_draft_arrives() {
    let mut sheet = SheetModel::new("code-review", 1);
    assert!(sheet.read(Ok(None)));
    sheet.draft_again();
    assert_eq!(sheet.write_own(), Some((CaseSection::Should, 0)));
    assert!(sheet.shows_cases());
    assert!(!sheet.offers_write_own());
    assert!(sheet.is_drafting(), "the draft goes on");
    assert_eq!(
        sheet.busy(Duration::from_secs(10)).as_deref(),
        Some("Drafting cases from SKILL.md (0:10)")
    );
    assert_eq!(
        sheet.drafting_note(
            Duration::from_secs(10),
            Some(domain::harness::HarnessId::ClaudeCode),
            Some("haiku")
        ),
        None,
        "the list shows, so only the busy line stays"
    );
    sheet
        .cases
        .set_prompt(CaseSection::Should, 0, "Review my change");
    sheet.drafted(Ok(drafted()));
    assert_eq!(sheet.phase, SheetPhase::Editing);
    assert_eq!(sheet.busy(Duration::ZERO), None);
    assert_eq!(
        prompts(&sheet, CaseSection::Should),
        [
            "Review my change",
            "Review this diff",
            "Check my staged change"
        ]
    );
    assert_eq!(sheet.save_count(), 5);
}

#[test]
fn add_edit_and_remove_change_the_count() {
    let mut sheet = drafted_sheet();
    let added = sheet.cases.add(CaseSection::ShouldNot);
    assert_eq!(added, 1);
    assert_eq!(
        sheet.section_label(CaseSection::ShouldNot),
        "Shouldn't load it, 1"
    );
    assert_eq!(sheet.save_count(), 4, "an empty case isn't saved");
    sheet
        .cases
        .set_prompt(CaseSection::ShouldNot, added, "  Fix CSS  ");
    assert_eq!(sheet.save_count(), 5);
    sheet.cases.remove(CaseSection::Should, 0);
    assert_eq!(
        sheet.section_label(CaseSection::Should),
        "Should load the skill, 1"
    );
    assert_eq!(
        prompts(&sheet, CaseSection::Should),
        ["Check my staged change"]
    );
    sheet.cases.remove(CaseSection::Should, 9);
    assert_eq!(sheet.save_count(), 4, "removing past the end does nothing");
    sheet.cases.set_passes_when(0, "The reply names notes.md");
    assert_eq!(
        sheet.cases.cases(CaseSection::Tasks)[0].passes_when,
        PassesWhen::Sentence("The reply names notes.md".to_owned())
    );
}

#[test]
fn save_is_disabled_at_zero_cases_and_while_saving() {
    let mut sheet = drafted_sheet();
    for section in CaseSection::ALL {
        while !sheet.cases.cases(section).is_empty() {
            sheet.cases.remove(section, 0);
        }
    }
    sheet.cases.add(CaseSection::Should);
    assert_eq!(sheet.save_count(), 0);
    assert!(!sheet.can_save());
    assert_eq!(
        sheet.section_label(CaseSection::Should),
        "Should load the skill, 0"
    );
    sheet
        .cases
        .set_prompt(CaseSection::Should, 0, "Review this");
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

#[test]
fn save_refuses_a_task_without_passes_when() {
    let mut sheet = drafted_sheet();
    let added = sheet.cases.add(CaseSection::Tasks);
    sheet
        .cases
        .set_prompt(CaseSection::Tasks, added, "Summarise main.py");
    let unchecked = sheet.cases.cases(CaseSection::Tasks)[added].clone();
    assert!(
        !sheet.says_passes_when_is_empty(&unchecked),
        "nothing says so before Save"
    );
    assert!(sheet.can_save(), "Save stays on, to say what is missing");
    assert!(!sheet.check_passes_when(), "Save stops");
    let empty = sheet.cases.cases(CaseSection::Tasks)[added].clone();
    assert!(sheet.says_passes_when_is_empty(&empty));
    let drafted_task = sheet.cases.cases(CaseSection::Tasks)[0].clone();
    assert!(!sheet.says_passes_when_is_empty(&drafted_task));
    sheet
        .cases
        .set_passes_when(added, "The reply is one paragraph");
    let filled = sheet.cases.cases(CaseSection::Tasks)[added].clone();
    assert!(!sheet.says_passes_when_is_empty(&filled));
    assert!(sheet.check_passes_when());
}

#[test]
fn save_builds_the_exact_draft_list() {
    let mut sheet = drafted_sheet();
    sheet.cases.set_prompt(CaseSection::Should, 1, "  ");
    let added = sheet.cases.add(CaseSection::Tasks);
    sheet
        .cases
        .set_prompt(CaseSection::Tasks, added, "Summarise main.py");
    sheet
        .cases
        .set_passes_when(added, "  The reply is one paragraph ");
    assert_eq!(
        sheet.cases.drafts(),
        [
            draft("Review this diff", DraftKind::ShouldLoad),
            draft("Write a haiku", DraftKind::ShouldNotLoad),
            task("Review notes.md", "findings.md lists a finding"),
            draft(
                "Summarise main.py",
                DraftKind::judged(Some("The reply is one paragraph".to_owned()))
            ),
        ]
    );
}

#[test]
fn edit_mode_keeps_each_case_s_id() {
    let files = suite_files_of(&drafted());
    let suite = suite_of(&files);
    let mut sheet = SheetModel::new("code-review", 4);
    assert!(!sheet.read(Ok(Some(&suite))), "cases: no draft");
    assert_eq!(sheet.phase, SheetPhase::Editing);
    assert_eq!(sheet.subtitle(), None, "nothing was drafted");
    assert_eq!(
        CaseSection::ALL.map(|section| sheet.section_label(section)),
        [
            "Should load the skill, 2",
            "Shouldn't load it, 1",
            "Tasks, 2"
        ]
    );
    let tasks = sheet.cases.cases(CaseSection::Tasks);
    assert_eq!(
        tasks
            .iter()
            .map(|case| (
                case.prompt.as_str(),
                case.passes_when.clone(),
                case.files.len()
            ))
            .collect::<Vec<_>>(),
        [
            (
                "Review notes.md",
                PassesWhen::Kept("findings.md lists a finding".to_owned()),
                1
            ),
            ("Write poem.md", PassesWhen::Kept(OWN_GRADERS.to_owned()), 0),
        ]
    );
    assert!(!sheet.can_save(), "nothing changed yet");
    sheet.cases.set_passes_when(0, "ignored");
    assert!(!sheet.can_save(), "a saved task's graders stay as written");
    sheet
        .cases
        .set_prompt(CaseSection::Tasks, 1, "Write poem.md as a haiku");
    assert!(sheet.can_save());
    assert!(sheet.check_passes_when(), "saved tasks keep their graders");
    let drafts = sheet.cases.drafts();
    assert!(drafts.iter().all(|draft| draft.id.is_some()), "{drafts:?}");
    assert_eq!(
        drafts.last(),
        Some(&DraftCase {
            id: Some(case_id("writes-a-file")),
            prompt: "Write poem.md as a haiku".to_owned(),
            kind: DraftKind::judged(None),
        })
    );
    // Written back, the case with its own graders keeps them byte for byte, and the drafted
    // task keeps its file.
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
    assert!(saved.contains(&(
        "evals/review-notes-md/fixtures/notes.md".to_owned(),
        b"# Notes\n".to_vec()
    )));
}

#[test]
fn a_failed_draft_offers_try_again_and_writing_your_own() {
    let mut sheet = SheetModel::new("code-review", 1);
    assert!(sheet.read(Ok(None)));
    sheet.draft_again();
    sheet.drafted(Err("Claude Code didn't answer within 3 minutes".to_owned()));
    assert_eq!(sheet.phase, SheetPhase::Drafting);
    assert!(!sheet.shows_cases());
    assert!(sheet.offers_write_own());
    assert_eq!(
        sheet.problem.as_ref().map(SheetProblem::message).as_deref(),
        Some("Couldn't draft cases: Claude Code didn't answer within 3 minutes.")
    );
    assert!(sheet.problem.as_ref().is_some_and(SheetProblem::retries));
    assert_eq!(sheet.busy(Duration::ZERO), None);
    assert_eq!(sheet.write_own(), Some((CaseSection::Should, 0)));
    assert_eq!(sheet.problem, None, "the person chose to write their own");
    assert!(sheet.shows_cases());
    assert!(!sheet.can_save());
    sheet
        .cases
        .set_prompt(CaseSection::Should, 0, "Review my change");
    assert!(sheet.can_save());
    sheet.draft_again();
    assert_eq!(sheet.phase, SheetPhase::Editing, "the list stays open");
    sheet.drafted(Ok(drafted()));
    assert_eq!(sheet.problem, None);
    assert_eq!(
        prompts(&sheet, CaseSection::Should),
        [
            "Review my change",
            "Review this diff",
            "Check my staged change"
        ]
    );
}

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
    assert!(!sheet.offers_write_own());
    assert_eq!(sheet.busy(Duration::ZERO), None);
}

#[test]
fn drafted_cases_keep_their_kinds() {
    let cases = SheetCases::drafted(&drafted());
    assert_eq!(cases.drafts(), drafted());
}

struct FakeDrafter {
    answer: Option<DraftResult>,
    asked: Rc<RefCell<Vec<DraftSource>>>,
}

impl EvalDrafter for FakeDrafter {
    fn draft(
        &self,
        source: DraftSource,
        _: Option<desktop_app::eval_drafts::DraftTarget>,
        _: Arc<AtomicBool>,
        cx: &App,
    ) -> Task<DraftResult> {
        self.asked.borrow_mut().push(source);
        self.answer.as_ref().map_or_else(
            || cx.background_spawn(std::future::pending()),
            |answer| Task::ready(answer.clone()),
        )
    }
}

fn install_drafter(
    answer: Option<DraftResult>,
    cx: &mut VisualTestContext,
) -> Rc<RefCell<Vec<DraftSource>>> {
    let asked = Rc::new(RefCell::new(Vec::new()));
    let drafter = FakeDrafter {
        answer,
        asked: Rc::clone(&asked),
    };
    cx.update(|_, cx| cx.set_global(EvalDrafts::new(Rc::new(drafter))));
    asked
}

fn untested_overview() -> EvalOverview {
    EvalOverview {
        untested: vec![UntestedSkill {
            resource_id: resource("code-review"),
            name: "code-review".to_owned(),
            head: Some((revision('a'), 1)),
            quality: Vec::new(),
        }],
        ..EvalOverview::default()
    }
}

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

/// [`open_sheet`], with the person asking for a draft.
fn open_drafting_sheet(
    shell: &Entity<KitlingDesktop>,
    source: SheetSource,
    cx: &mut VisualTestContext,
) -> (Entity<EvalsView>, Entity<super::eval_sheet_view::EvalSheet>) {
    let opened = open_sheet(shell, source, cx);
    crate::test_harness::click("eval-sheet-draft", cx);
    settle(cx);
    opened
}

fn sheet_node(
    cx: &mut VisualTestContext,
    id: impl Into<gpui::ElementId>,
) -> gpui_base::test_support::ElementSnapshot {
    let id = id.into();
    let sheet =
        crate::test_harness::topmost_sheet(cx).unwrap_or_else(|| panic!("eval sheet window open"));
    cx.cx
        .update_window(sheet, |_, window, _| rendered_node(window, id))
        .unwrap_or_else(|error| panic!("read eval sheet node: {error}"))
}

fn draft_source() -> DraftSource {
    DraftSource {
        name: "code-review".to_owned(),
        slug: "code-review".to_owned(),
        description: "Reviews a diff for bugs before it is merged.".to_owned(),
        body: "# Code review\n\nRead the diff, then list each bug with its line.\n".to_owned(),
        invocation: SkillInvocation::ModelOrUser,
    }
}

fn source() -> SheetSource {
    SheetSource::for_test(
        draft_source(),
        vec![("SKILL.md".to_owned(), b"# Code review\n".to_vec())],
    )
}

#[gpui::test]
fn opening_a_skill_runs_nothing_until_the_person_asks_for_a_draft(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    let asked = install_drafter(Some(Ok(drafted())), cx);
    let (_, sheet) = open_sheet(&shell, source(), cx);
    assert!(asked.borrow().is_empty(), "no model runs yet");
    assert_eq!(
        sheet_node(cx, "eval-sheet-start").label(),
        Some(start_line(None).as_str())
    );
    assert_eq!(
        sheet_node(cx, "eval-sheet-write-own").label(),
        Some(WRITE_YOUR_OWN)
    );
    crate::test_harness::click("eval-sheet-draft", cx);
    settle(cx);
    assert_eq!(*asked.borrow(), [draft_source()]);
    assert!(sheet.read_with(cx, |sheet, _| sheet.model.shows_cases()));
}

#[gpui::test]
fn writing_your_own_cases_never_runs_a_model(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    let asked = install_drafter(Some(Ok(drafted())), cx);
    let (_, sheet) = open_sheet(&shell, source(), cx);
    crate::test_harness::click("eval-sheet-write-own", cx);
    settle(cx);
    assert!(asked.borrow().is_empty());
    sheet.read_with(cx, |sheet, _| {
        assert_eq!(sheet.model.cases.cases(CaseSection::Should).len(), 1);
        assert_eq!(sheet.model.busy(Duration::ZERO), None);
    });
}

#[gpui::test]
fn the_sheet_drafts_from_skill_md_into_tabbed_sections(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    let asked = install_drafter(Some(Ok(drafted())), cx);
    let (_, sheet) = open_drafting_sheet(&shell, source(), cx);
    assert_eq!(*asked.borrow(), [draft_source()]);
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.model.save_count()), 4);
    assert_eq!(
        sheet_node(cx, "eval-sheet-section-0").label(),
        Some("Should load the skill, 2"),
        "starts on the first non-empty section"
    );
    assert_eq!(
        sheet_node(cx, "eval-sheet-remove-0-1").label(),
        Some(remove_label(CaseSection::Should, 1).as_str())
    );
    crate::test_harness::click("eval-sheet-remove-0-0", cx);
    settle(cx);
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet
            .model
            .section_label(CaseSection::Should)),
        "Should load the skill, 1"
    );
    sheet.update(cx, |sheet, cx| {
        sheet.set_active_section(CaseSection::Tasks, cx);
    });
    settle(cx);
    assert_eq!(
        sheet_node(cx, "eval-sheet-section-2").label(),
        Some("Tasks, 1")
    );
    assert_eq!(
        sheet_node(cx, "eval-sheet-files-0").label(),
        Some("notes.md"),
        "a task shows the files it starts from"
    );
    crate::test_harness::click("eval-sheet-file-0-0", cx);
    settle(cx);
    assert!(
        crate::test_harness::drawn("eval-sheet-file-preview-0-0", cx),
        "clicking an included file expands its preview"
    );
}

#[gpui::test]
fn without_a_helper_harness_the_sheet_opens_on_your_own_cases(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    let asked = install_drafter(Some(Ok(drafted())), cx);
    cx.update(|_, cx| {
        desktop_app::eval_harnesses::EvalHarnesses::install_fixed(
            vec![(domain::harness::HarnessId::Pi, "0.78")],
            cx,
        );
    });
    let (_, sheet) = open_sheet(&shell, source(), cx);
    assert!(asked.borrow().is_empty(), "no draft starts");
    sheet.read_with(cx, |sheet, _| {
        assert!(sheet.model.shows_cases());
        assert!(!sheet.model.is_drafting());
        assert_eq!(sheet.model.subtitle(), Some(super::eval_sheet::NO_DRAFTER));
    });
    assert_eq!(
        sheet_node(cx, "eval-sheet-subtitle").label(),
        Some(super::eval_sheet::NO_DRAFTER)
    );
}

#[gpui::test]
fn trying_again_still_knows_that_no_harness_can_draft(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    let asked = install_drafter(Some(Ok(drafted())), cx);
    cx.update(|_, cx| {
        desktop_app::eval_harnesses::EvalHarnesses::install_fixed(
            vec![(domain::harness::HarnessId::Pi, "0.78")],
            cx,
        );
    });
    let (_, sheet) = open_sheet(&shell, source(), cx);
    sheet.update_in(cx, |sheet, window, cx| {
        sheet.receive_source(Err("the Library was busy".to_owned()), window, cx);
    });
    settle(cx);
    crate::test_harness::click("eval-sheet-retry", cx);
    sheet.update_in(cx, |sheet, window, cx| {
        sheet.receive_source(Ok(source()), window, cx);
    });
    settle(cx);
    assert!(asked.borrow().is_empty(), "no draft starts");
    sheet.read_with(cx, |sheet, _| {
        assert!(sheet.model.shows_cases());
        assert_eq!(
            sheet.model.cases.cases(CaseSection::Should).len(),
            1,
            "one empty case to write"
        );
        assert_eq!(sheet.model.subtitle(), Some(super::eval_sheet::NO_DRAFTER));
    });
}

#[gpui::test]
fn drafting_counts_its_time_and_the_list_can_open_meanwhile(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(None, cx);
    let (_, sheet) = open_drafting_sheet(&shell, source(), cx);
    // What the line is announced as, and what it shows.
    let busy = |cx: &mut VisualTestContext| {
        let label = sheet_node(cx, "eval-sheet-busy").label().map(str::to_owned);
        let shown = sheet.read_with(cx, |sheet, cx| sheet.model.busy(sheet.draft_elapsed(cx)));
        (label, shown)
    };
    let announced = Some(DRAFTING.to_owned());
    assert_eq!(busy(cx), (announced.clone(), Some(DRAFTING.to_owned())));
    cx.executor().advance_clock(Duration::from_secs(24));
    settle(cx);
    assert_eq!(
        busy(cx),
        (
            announced.clone(),
            Some("Drafting cases from SKILL.md (0:24)".to_owned())
        )
    );
    assert_eq!(
        sheet_node(cx, "eval-sheet-drafting-note").label(),
        Some("Usually under a minute.")
    );
    cx.executor().advance_clock(Duration::from_secs(48));
    settle(cx);
    assert_eq!(
        busy(cx),
        (
            announced,
            Some("Drafting cases from SKILL.md (1:12)".to_owned())
        )
    );
    assert_eq!(
        sheet_node(cx, "eval-sheet-drafting-note").label(),
        Some(TAKING_LONGER)
    );
    crate::test_harness::click("eval-sheet-write-own", cx);
    settle(cx);
    assert!(sheet.read_with(cx, |sheet, _| sheet.model.shows_cases()));
    assert_eq!(
        sheet_node(cx, "eval-sheet-remove-0-0").label(),
        Some("Remove should-load case 1"),
        "one case to write in"
    );
    assert!(busy(cx).1.is_some(), "the draft goes on over the list");
}

#[gpui::test]
fn a_failed_draft_offers_try_again_and_writing_your_own_cases(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(
        Some(Err("Claude Code didn't answer within 3 minutes".to_owned())),
        cx,
    );
    let (_, sheet) = open_drafting_sheet(&shell, source(), cx);
    assert_eq!(
        sheet_node(cx, "eval-sheet-problem").label(),
        Some("Couldn't draft cases: Claude Code didn't answer within 3 minutes.")
    );
    assert_eq!(
        sheet_node(cx, "eval-sheet-retry").label(),
        Some(crate::presenters::TRY_AGAIN)
    );
    assert_eq!(
        sheet_node(cx, "eval-sheet-write-own").label(),
        Some(WRITE_YOUR_OWN)
    );
    assert!(!sheet.read_with(cx, |sheet, _| sheet.model.shows_cases()));
}

#[gpui::test]
fn save_says_a_task_needs_its_passes_when(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(
        Some(Ok(vec![draft(
            "Summarise main.py",
            DraftKind::judged(None),
        )])),
        cx,
    );
    let (view, sheet) = open_drafting_sheet(&shell, source(), cx);
    sheet.update(cx, super::eval_sheet_view::EvalSheet::save);
    settle(cx);
    assert_eq!(
        sheet_node(cx, "eval-sheet-passes-when-empty-0").label(),
        Some(PASSES_WHEN_EMPTY)
    );
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.model.phase),
        SheetPhase::Editing,
        "nothing was submitted"
    );
    assert!(view.read_with(cx, |view, _| view.sheet().is_some()));
}

#[gpui::test]
fn a_save_that_can_t_start_keeps_the_sheet_and_its_edits(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(Some(Ok(drafted())), cx);
    let (view, sheet) = open_drafting_sheet(&shell, source(), cx);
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
