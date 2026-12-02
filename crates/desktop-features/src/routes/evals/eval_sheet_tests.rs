//! The Add eval sheet: its state and words (pure), and the sheet over the Evals page with a fake
//! drafter, so no Claude Code ever runs.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::eval_sheet::{
    AfterSave, CaseSection, DRAFTED, DRAFTING, OWN_GRADERS, PASSES_WHEN_EMPTY, PassesWhen, READING,
    SheetCases, SheetModel, SheetPhase, SheetProblem, TAKING_LONGER, draft_failed, drafting_line,
    drafting_note, files_line, passes_when_label, prompt_label, read_failed, remove_label,
    save_failed, save_label, saving_makes, title,
};
use super::eval_sheet_view::SheetSource;
use super::evals_view::EvalsView;
use super::model_picker::ModelCatalogs;
use crate::actions::ShowEvals;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{root_shell_window, settle};
use desktop_app::eval_drafts::{DraftResult, EvalDrafter, EvalDrafts};
use desktop_ui::rendered_node;
use domain::eval_drafting::{DraftSource, SkillInvocation};
use domain::eval_suite::{CaseFixture, CaseId, EvalSuite, WorkspacePath};
use domain::eval_suite_reader::{DraftCase, DraftKind, SuiteFile, read_suite, suite_files};
use domain::identifiers::{ResourceId, RevisionId};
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

/// A drafted task starting from notes.md.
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
    sheet.draft_again();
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
    assert_eq!(save_label(13), "Save 13 cases");
    assert_eq!(save_label(1), "Save 1 case");
    assert_eq!(save_label(0), "Save");
    assert_eq!(saving_makes(3), "Saving makes v3");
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
    assert_eq!(PASSES_WHEN_EMPTY, "Say what a good result does.");
    assert_eq!(
        DRAFTED,
        "Drafted from SKILL.md. Edit or remove any before saving."
    );
    assert_eq!(
        files_line(&[fixture("changes.patch", ""), fixture("notes.md", "")]).as_deref(),
        Some("changes.patch, notes.md")
    );
    assert_eq!(files_line(&[]), None);
}

/// Drafting shows its elapsed time after 5 s, says how long it usually takes on the drafting
/// model, and after a minute that it is taking longer.
#[test]
fn drafting_says_how_long_it_has_taken() {
    assert_eq!(
        drafting_line(Duration::from_secs(4)),
        "Drafting cases from SKILL.md…"
    );
    assert_eq!(
        drafting_line(Duration::from_secs(24)),
        "Drafting cases from SKILL.md · 0:24"
    );
    assert_eq!(
        drafting_line(Duration::from_secs(72)),
        "Drafting cases from SKILL.md · 1:12"
    );
    assert_eq!(
        drafting_note(Duration::from_secs(24), Some("haiku")),
        "Usually under a minute, on Claude Code · haiku."
    );
    assert_eq!(
        drafting_note(Duration::from_secs(24), None),
        "Usually under a minute."
    );
    assert_eq!(
        drafting_note(Duration::from_secs(60), Some("haiku")),
        TAKING_LONGER
    );
    assert_eq!(TAKING_LONGER, "Taking longer than usual.");
}

/// A draft fills each section with its kind, in the order drafted, and says it was drafted;
/// a task keeps the files it starts from.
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

/// Reading shows its busy line; drafting shows the drafting line, how long it usually takes,
/// and Write your own cases, but no list or Save.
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
        Some("Drafting cases from SKILL.md · 0:24")
    );
    assert_eq!(
        sheet
            .drafting_note(Duration::from_secs(24), Some("haiku"))
            .as_deref(),
        Some("Usually under a minute, on Claude Code · haiku.")
    );
    assert!(sheet.offers_write_own());
    assert!(!sheet.shows_cases());
    assert!(!sheet.can_save());
    assert_eq!(sheet.subtitle(), None);
}

/// Write your own cases opens the list at once with a case to write; the draft goes on, and
/// its cases join after the ones written meanwhile.
#[test]
fn cases_written_while_drafting_stay_when_the_draft_arrives() {
    let mut sheet = SheetModel::new("code-review", 1);
    assert!(sheet.read(Ok(None)));
    sheet.draft_again();
    assert_eq!(sheet.write_own(), Some((CaseSection::Should, 0)));
    assert!(sheet.shows_cases());
    assert!(!sheet.offers_write_own());
    assert!(sheet.drafting, "the draft goes on");
    assert_eq!(
        sheet.busy(Duration::from_secs(10)).as_deref(),
        Some("Drafting cases from SKILL.md · 0:10")
    );
    assert_eq!(
        sheet.drafting_note(Duration::from_secs(10), Some("haiku")),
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

/// Adding, editing and removing change what Save writes; an empty case never counts.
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

/// Save is off with nothing to write, and while a save is in flight.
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
    assert_eq!(
        sheet.primary_save(),
        AfterSave::RunQuickCheck,
        "a first eval's sheet leads with Save and run quick check"
    );
    sheet.saving(AfterSave::RunQuickCheck);
    assert_eq!(sheet.after_save, AfterSave::RunQuickCheck);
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

/// Save refuses a new task with no Passes when, saying so under that task until it has one.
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

/// Save writes exactly the cases with a prompt, trimmed, trigger cases first; a drafted task
/// brings its files.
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

/// A skill with cases opens them, each with its id, so Save keeps its files; Save waits for a
/// change, and a saved task's graders and files show read-only.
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

/// A failed draft says why, with Try again and Write your own cases, and no list until the
/// person opens it; drafting again keeps what was written.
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
    assert!(!sheet.offers_write_own());
    assert_eq!(sheet.busy(Duration::ZERO), None);
}

#[test]
fn drafted_cases_keep_their_kinds() {
    let cases = SheetCases::drafted(&drafted());
    assert_eq!(cases.drafts(), drafted());
}

/// Drafts by answering `answer` (or never, with `None`), recording what it was asked.
struct FakeDrafter {
    answer: Option<DraftResult>,
    asked: Rc<RefCell<Vec<DraftSource>>>,
}

impl EvalDrafter for FakeDrafter {
    fn draft(&self, source: DraftSource, _: Arc<AtomicBool>, cx: &App) -> Task<DraftResult> {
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
            quality: Vec::new(),
        }],
        loads: std::collections::BTreeMap::new(),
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

/// What code-review's head gives a draft: its `SKILL.md` body and that the model may load it.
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

/// The picker's skill opens a sheet that drafts from its `SKILL.md` and shows the drafted
/// cases in one list, each with its own remove button.
#[gpui::test]
fn the_sheet_drafts_from_skill_md_into_one_list(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    let asked = install_drafter(Some(Ok(drafted())), cx);
    let (_, sheet) = open_sheet(&shell, source(), cx);
    assert_eq!(*asked.borrow(), [draft_source()]);
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.model.save_count()), 4);
    cx.update(|window, _| {
        assert_eq!(
            CaseSection::ALL.map(|section| rendered_node(
                window,
                format!("eval-sheet-section-{}", section.index())
            )
            .label()
            .map(str::to_owned)),
            [
                Some("Should load the skill, 2".to_owned()),
                Some("Shouldn't load it, 1".to_owned()),
                Some("Tasks, 1".to_owned()),
            ],
            "every section shows at once"
        );
        assert_eq!(
            rendered_node(window, "eval-sheet-remove-0-1").label(),
            Some(remove_label(CaseSection::Should, 1).as_str())
        );
        assert_eq!(
            rendered_node(window, "eval-sheet-files-0").label(),
            Some("notes.md"),
            "a task shows the files it starts from"
        );
    });
    let remove = cx.update(|window, _| rendered_node(window, "eval-sheet-remove-0-0"));
    cx.simulate_click(remove.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet
            .model
            .section_label(CaseSection::Should)),
        "Should load the skill, 1"
    );
}

/// Without Claude Code nothing can draft: the sheet opens straight on an empty case of the
/// person's own, saying why in one line, and never starts a draft that could only fail.
#[gpui::test]
fn without_claude_code_the_sheet_opens_on_your_own_cases(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    let asked = install_drafter(Some(Ok(drafted())), cx);
    cx.update(|_, cx| {
        desktop_app::eval_harnesses::EvalHarnesses::install_fixed(
            vec![(domain::harness::HarnessId::Codex, "0.98")],
            cx,
        );
    });
    let (_, sheet) = open_sheet(&shell, source(), cx);
    assert!(asked.borrow().is_empty(), "no draft starts");
    sheet.read_with(cx, |sheet, _| {
        assert!(sheet.model.shows_cases());
        assert!(!sheet.model.drafting);
        assert_eq!(sheet.model.subtitle(), Some(super::eval_sheet::NO_DRAFTER));
    });
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-subtitle").label(),
            Some(super::eval_sheet::NO_DRAFTER)
        );
    });
}

/// While drafting, the elapsed time shows after 5 s and "Taking longer than usual." after a
/// minute, on the executor's clock, under a steady accessible name a screen reader announces
/// once; Write your own cases opens the list meanwhile.
#[gpui::test]
fn drafting_counts_its_time_and_the_list_can_open_meanwhile(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(None, cx);
    let (_, sheet) = open_sheet(&shell, source(), cx);
    // What the line is announced as, and what it shows.
    let busy = |cx: &mut VisualTestContext| {
        let label = cx.update(|window, _| {
            rendered_node(window, "eval-sheet-busy")
                .label()
                .map(str::to_owned)
        });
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
            Some("Drafting cases from SKILL.md · 0:24".to_owned())
        )
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-drafting-note").label(),
            Some("Usually under a minute.")
        );
    });
    cx.executor().advance_clock(Duration::from_secs(48));
    settle(cx);
    assert_eq!(
        busy(cx),
        (
            announced,
            Some("Drafting cases from SKILL.md · 1:12".to_owned())
        )
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-drafting-note").label(),
            Some(TAKING_LONGER)
        );
    });
    let write_own = cx.update(|window, _| rendered_node(window, "eval-sheet-write-own"));
    cx.simulate_click(write_own.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert!(sheet.read_with(cx, |sheet, _| sheet.model.shows_cases()));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-remove-0-0").label(),
            Some("Remove should-load case 1"),
            "one case to write in"
        );
    });
    assert!(busy(cx).1.is_some(), "the draft goes on over the list");
}

/// A failed draft shows its alert with Try again and Write your own cases, and no list.
#[gpui::test]
fn a_failed_draft_offers_try_again_and_writing_your_own_cases(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(
        Some(Err("Claude Code didn't answer within 3 minutes".to_owned())),
        cx,
    );
    let (_, sheet) = open_sheet(&shell, source(), cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-problem").label(),
            Some("Couldn't draft cases: Claude Code didn't answer within 3 minutes.")
        );
        assert_eq!(
            rendered_node(window, "eval-sheet-retry").label(),
            Some("Try again")
        );
        assert_eq!(
            rendered_node(window, "eval-sheet-write-own").label(),
            Some("Write your own cases")
        );
    });
    assert!(!sheet.read_with(cx, |sheet, _| sheet.model.shows_cases()));
}

/// Save with a new task lacking its Passes when keeps the sheet open and says so under it.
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
    let (view, sheet) = open_sheet(&shell, source(), cx);
    sheet.update(cx, |sheet, cx| sheet.save(AfterSave::Close, cx));
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-passes-when-empty-0").label(),
            Some(PASSES_WHEN_EMPTY)
        );
    });
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.model.phase),
        SheetPhase::Editing,
        "nothing was submitted"
    );
    assert!(view.read_with(cx, |view, _| view.sheet().is_some()));
}

/// Save without an open Library keeps the sheet open with its edits and says why.
#[gpui::test]
fn a_save_that_can_t_start_keeps_the_sheet_and_its_edits(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = root_shell_window(cx);
    install_drafter(Some(Ok(drafted())), cx);
    let (view, sheet) = open_sheet(&shell, source(), cx);
    sheet.update(cx, |sheet, cx| sheet.save(AfterSave::Close, cx));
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
    let mut models = SheetModels::new(setup.models(), setup.efforts(), &pins);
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
    let one = engine::eval_estimate::Parallelism::ONE_PER_HARNESS;
    // The two harnesses run side by side: as long as one harness's 4 trials.
    assert_eq!(
        models
            .footer_line(
                &shapes,
                &stats,
                one,
                &resource_id,
                &ModelCatalogs::default()
            )
            .as_deref(),
        Some("8 trials · about 3–5 min · Claude Code (sonnet) · Codex (o3)")
    );
    models.toggle(Codex, false);
    models.set_model(ClaudeCode, "opus");
    assert!(models.changed());
    assert_eq!(
        models
            .footer_line(
                &shapes,
                &stats,
                one,
                &resource_id,
                &ModelCatalogs::default()
            )
            .as_deref(),
        Some("4 trials · about 3–5 min · Claude Code (opus)")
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
        models.footer_line(
            &shapes,
            &stats,
            one,
            &resource_id,
            &ModelCatalogs::default()
        ),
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
    install_drafter(Some(Ok(drafted())), cx);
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
    let (_, sheet) = open_sheet(&shell, SheetSource::for_test(draft_source(), files), cx);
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
            .is_some_and(|line| line.ends_with("· Claude Code (sonnet) · Codex (gpt-5-codex)")),
        "{line:?}"
    );
    let change = cx.update(|window, _| rendered_node(window, "eval-sheet-change-models"));
    cx.simulate_click(change.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    sheet.update_in(cx, |sheet, window, cx| {
        sheet.pick_model(
            ClaudeCode,
            super::model_picker::ModelValue {
                pick: super::eval_setup::ModelPick::Chosen("opus".to_owned()),
                effort: domain::eval_suite::EvalEffort::new("high").ok(),
            },
            window,
            cx,
        );
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "eval-sheet-model-menu-claude-code").label(),
            Some("Model for Claude Code"),
            "each harness picks its model and effort with its picker"
        );
    });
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
        assert_eq!(
            rendered_node(window, "eval-sheet-save-and-run").label(),
            Some("Save and run quick check"),
            "Save and run quick check sits beside Save"
        );
    });
    assert_eq!(
        config.as_deref(),
        Some("[models]\nclaude-code = \"opus\"\n\n[efforts]\nclaude-code = \"high\"\n"),
        "the effort is written beside the model"
    );
}

/// A Library that records each run it is asked to start and holds it going: nothing runs, and
/// a run queued behind another stays queued.
struct HoldingRecorder(Rc<RefCell<Vec<engine::eval_checks::EvalRunStart>>>);

impl desktop_app::eval_runs::EvalLibrary for HoldingRecorder {
    fn read_overview(
        &self,
        _: &App,
    ) -> Task<Result<EvalOverview, desktop_app::supervisor::SupervisorRequestError>> {
        Task::ready(Err(
            desktop_app::supervisor::SupervisorRequestError::Failed("no overview".to_owned()),
        ))
    }

    fn start_run(
        &self,
        start: engine::eval_checks::EvalRunStart,
        _: runtime::preferences::eval_setup::EvalSetup,
        _: runtime::evals::waits::RunBudget,
        cx: &App,
    ) -> Task<Result<desktop_app::supervisor::evals::StartedEvalRun, runtime::evals::EvalRunFailure>>
    {
        self.0.borrow_mut().push(start);
        cx.background_executor().spawn(std::future::pending())
    }

    fn cancel_run(&self, _: &domain::eval_run::EvalRunId) -> bool {
        false
    }

    fn submit(
        &self,
        _: engine::mutations::LibraryMutation,
    ) -> Option<async_channel::Receiver<runtime::outcomes::LibraryMutationUpdate>> {
        None
    }

    fn watch_changes(&self) -> Option<async_channel::Receiver<()>> {
        None
    }

    fn running_run(&self) -> Option<runtime::scheduling::eval_lane::RunningRun> {
        None
    }

    fn watch_lane(&self) -> Option<async_channel::Receiver<()>> {
        None
    }
}

/// What [`save_and_run_quick_check`] leaves: the skill, the runs, what was asked to start, and
/// the version the quick check ran on.
type QuickCheckSaved = (
    ResourceId,
    Entity<desktop_app::eval_runs::EvalRuns>,
    Vec<engine::eval_checks::EvalRunStart>,
    Option<(RevisionId, u32)>,
);

/// Save and run quick check on a real Library: the sheet saves the eval as the skill's next
/// version, the page reads it again, and the quick check of that version starts, or, while
/// `another` skill's run goes, queues behind it. Returns the runs and what was asked to start.
fn save_and_run_quick_check(
    another: Option<&str>,
    cx: &mut gpui::TestAppContext,
) -> QuickCheckSaved {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use domain::harness::HarnessId;
    use gpui::AppContext as _;

    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill = library
        .create_described_skill(
            "code-review",
            "Reviews a diff for bugs before it is merged.",
            "# Code review\n",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    install_drafter(Some(Ok(drafted())), cx);
    cx.update(|_, cx| {
        desktop_app::eval_harnesses::EvalHarnesses::install_fixed(
            vec![(HarnessId::ClaudeCode, "2.1.330")],
            cx,
        );
        drop(desktop_app::preference_writer::set_eval_setup_with(
            eval_setup(&[(HarnessId::ClaudeCode, "sonnet")]),
            cx,
            |_| Ok(()),
        ));
    });
    shell.update_in(cx, |shell, window, cx| {
        shell.show_evals(&ShowEvals, window, cx);
    });
    settle_library(cx);
    let view = shell.read_with(cx, |shell, _| {
        shell
            .evals_view
            .clone()
            .unwrap_or_else(|| panic!("visiting Evals builds its view"))
    });
    let started = Rc::new(RefCell::new(Vec::new()));
    let recorder: Rc<dyn desktop_app::eval_runs::EvalLibrary> =
        Rc::new(HoldingRecorder(Rc::clone(&started)));
    let runs = view.update(cx, |view, cx| {
        let runs = cx.new(|cx| desktop_app::eval_runs::EvalRuns::new(recorder, cx));
        if let Some(another) = another {
            runs.update(cx, |runs, cx| {
                runs.show_run(
                    resource(another),
                    domain::eval_run::EvalRunId::try_new("run-1")
                        .unwrap_or_else(|error| panic!("{error:?}")),
                    desktop_app::eval_runs::LiveRun::new(
                        engine::eval_run::RunDepth::QuickCheck,
                        engine::eval_estimate::Parallelism::ONE_PER_HARNESS,
                        engine::eval_estimate::TrialStats::default(),
                    ),
                    domain::eval_run::EvalTrigger::Manual,
                    cx,
                );
            });
        }
        view.follow_runs(runs.clone(), cx);
        view.refresh(cx);
        runs
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| view.open_sheet(&skill, window, cx));
    settle_library(cx);
    let sheet = view.read_with(cx, |view, _| {
        view.sheet()
            .cloned()
            .unwrap_or_else(|| panic!("the sheet opened"))
    });
    assert!(
        sheet.read_with(cx, |sheet, _| sheet.model.can_save()),
        "the drafted cases can be saved"
    );
    sheet.update(cx, |sheet, cx| sheet.save(AfterSave::RunQuickCheck, cx));
    settle_library(cx);
    assert!(
        view.read_with(cx, |view, _| view.sheet().is_none()),
        "the save landed and the sheet closed"
    );
    let head = view.read_with(cx, |view, _| {
        view.card(&skill).and_then(|card| card.head.clone())
    });
    let started = started.borrow().clone();
    (skill, runs, started, head)
}

/// Save and run quick check saves through the Library, reads the page again, then starts a
/// quick check of exactly the version it saved.
#[gpui::test]
fn save_and_run_quick_check_starts_the_saved_version(cx: &mut gpui::TestAppContext) {
    let (skill, runs, started, head) = save_and_run_quick_check(None, cx);
    let (revision, version) = head.unwrap_or_else(|| panic!("the page shows the saved eval"));
    assert_eq!(version, 2, "the eval saved as the skill's v2");
    assert_eq!(started.len(), 1, "one run starts: {started:?}");
    assert_eq!(
        (
            &started[0].resource_id,
            &started[0].head,
            started[0].depth,
            started[0].baseline.as_ref()
        ),
        (
            &skill,
            &revision,
            engine::eval_run::RunDepth::QuickCheck,
            None
        )
    );
    assert_eq!(
        cx.update(|cx| runs.read(cx).current().map(|run| run.resource_id.clone())),
        Some(skill)
    );
}

/// While another skill's run goes, Save and run quick check queues the quick check behind it.
#[gpui::test]
fn save_and_run_quick_check_queues_while_another_run_goes(cx: &mut gpui::TestAppContext) {
    let (skill, runs, started, _) = save_and_run_quick_check(Some("api-design"), cx);
    assert_eq!(started.len(), 1, "its start was asked for: {started:?}");
    assert_eq!(started[0].resource_id, skill);
    let (current, queued) = cx.update(|cx| {
        let runs = runs.read(cx);
        (
            runs.current().map(|run| run.resource_id.clone()),
            runs.queued()
                .map(|run| run.resource_id.clone())
                .collect::<Vec<_>>(),
        )
    });
    assert_eq!(current, Some(resource("api-design")));
    assert_eq!(queued, [skill]);
}
