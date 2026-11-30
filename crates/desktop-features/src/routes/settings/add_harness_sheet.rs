//! The Add a harness sheet (docs/library-control-plan.md, Phase 6; wireframe L8): a name, the
//! app's skills folder (typed, or picked with Choose) and, optionally, the folder it reads
//! inside each Project.
//!
//! Kitling reads the skills folder once typing pauses and says what it found. Add harness is
//! never disabled: pressing it saves through `runtime::custom_harness`, which builds the spec
//! and reads it back through the spec parser and validator, or names each field's problem
//! under it. Edit opens the same sheet on a harness the person added; its file name stays.

use std::path::PathBuf;
use std::time::Duration;

use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, Role, SharedString, Subscription, Task, Window,
    div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use runtime::custom_harness::{
    self, CustomHarness, DraftProblems, FolderCheck, HarnessDraft, SaveError,
};

use super::harness_presenters::{
    self as copy, ADD_HARNESS, CANCEL, CHOOSE, CHOOSE_PROMPT, IN_EACH_PROJECT, NAME,
    NOWHERE_TO_SAVE, PROJECT_FOLDER_PROBLEM, PROJECT_HINT, SAVE, SHEET_BODY, SKILLS_FOLDER,
};

/// How long the skills folder waits after the last keystroke before Kitling reads it.
pub(crate) const FOLDER_CHECK_PAUSE: Duration = Duration::from_millis(400);

/// The sheet's width, as the other Settings sheets.
pub(crate) const SHEET_WIDTH: f32 = 520.;

/// Width of the field labels, so the fields line up.
const LABEL_WIDTH: f32 = 112.;

/// The sheet saved a harness.
pub(crate) enum AddHarnessEvent {
    Saved {
        harness: CustomHarness,
        /// Added, rather than an edit of one already saved.
        added: bool,
    },
}

/// The sheet's fields and what Kitling found.
pub(crate) struct AddHarnessSheet {
    name: Entity<InputState>,
    folder: Entity<InputState>,
    project: Entity<InputState>,
    /// The harness being changed; `None` while adding one.
    editing: Option<CustomHarness>,
    /// The person's other saved harnesses, whose folders are theirs.
    others: Vec<CustomHarness>,
    /// The home folder `~` names: the one the harnesses are read from.
    home: Option<PathBuf>,
    /// Where specs are saved; `None`: nowhere on this Mac.
    directory: Option<PathBuf>,
    /// The last folder check, with the text it read.
    check: Option<(String, FolderCheck)>,
    check_task: Option<Task<()>>,
    /// Each field's problem after the last press of Add harness.
    problems: DraftProblems,
    /// A save that failed for a reason no field names.
    failure: Option<String>,
    saving: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AddHarnessEvent> for AddHarnessSheet {}

impl AddHarnessSheet {
    pub(crate) fn new(
        editing: Option<CustomHarness>,
        others: Vec<CustomHarness>,
        home: Option<PathBuf>,
        directory: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = editing
            .as_ref()
            .map(|editing| editing.draft.clone())
            .unwrap_or_default();
        let mut input = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(placeholder)
            })
        };
        let name = input(draft.name, "Hermes", cx);
        let folder = input(draft.skills_folder, "~/.hermes/skills", cx);
        let project = input(draft.project_folder, ".hermes/skills", cx);
        let subscriptions = vec![
            cx.subscribe(&name, |sheet, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    sheet.problems.name = None;
                    cx.notify();
                }
            }),
            cx.subscribe(&folder, |sheet, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    sheet.problems.folder = None;
                    sheet.schedule_check(cx);
                }
            }),
            cx.subscribe(&project, |sheet, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    sheet.problems.project_folder = false;
                    cx.notify();
                }
            }),
        ];
        name.update(cx, |name, cx| name.focus(window, cx));
        let mut sheet = Self {
            name,
            folder,
            project,
            editing,
            others,
            home,
            directory,
            check: None,
            check_task: None,
            problems: DraftProblems::default(),
            failure: None,
            saving: false,
            _subscriptions: subscriptions,
        };
        sheet.schedule_check(cx);
        sheet
    }

    /// The sheet's title.
    pub(crate) fn title(&self) -> String {
        copy::sheet_title(
            self.editing
                .as_ref()
                .map(|editing| editing.draft.name.as_str()),
        )
    }

    fn folder_text(&self, cx: &App) -> String {
        self.folder.read(cx).value().to_string()
    }

    /// Reads the folder once typing pauses; nothing is said while the field is empty.
    fn schedule_check(&mut self, cx: &mut Context<Self>) {
        let text = self.folder_text(cx);
        let Some(home) = self.home.clone().filter(|_| !text.trim().is_empty()) else {
            self.check = None;
            self.check_task = None;
            cx.notify();
            return;
        };
        let others = self.others.clone();
        let editing = self.editing.as_ref().map(|editing| editing.harness);
        self.check_task = Some(cx.spawn(async move |sheet, cx| {
            cx.background_executor().timer(FOLDER_CHECK_PAUSE).await;
            let read = text.clone();
            let check = cx
                .background_spawn(async move {
                    custom_harness::check_folder(&home, &read, editing, &others)
                })
                .await;
            let _ = sheet.update(cx, |sheet, cx| {
                sheet.check = Some((text, check));
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Choose: the folder picker; the folder chosen is spelled from `~` and read at once.
    pub(crate) fn choose_folder(&self, window: &Window, cx: &Context<Self>) {
        let chosen = crate::features::library_file::choose_folder(CHOOSE_PROMPT, cx);
        let home = self.home.clone();
        cx.spawn_in(window, async move |sheet, cx| {
            let Ok(Some(folder)) = chosen.await else {
                return;
            };
            let _ = sheet.update_in(cx, |sheet, window, cx| {
                let text = home.as_deref().map_or_else(
                    || folder.to_string_lossy().into_owned(),
                    |home| custom_harness::spelled(home, &folder),
                );
                sheet
                    .folder
                    .update(cx, |input, cx| input.set_value(text, window, cx));
                sheet.problems.folder = None;
                sheet.schedule_check(cx);
            });
        })
        .detach();
    }

    /// Add harness (Save when editing): saves, or names each field's problem under it.
    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let (Some(directory), Some(home)) = (self.directory.clone(), self.home.clone()) else {
            self.failure = Some(NOWHERE_TO_SAVE.to_owned());
            cx.notify();
            return;
        };
        let draft = HarnessDraft {
            name: self.name.read(cx).value().to_string(),
            skills_folder: self.folder_text(cx),
            project_folder: self.project.read(cx).value().to_string(),
        };
        let editing = self.editing.clone();
        let others = self.others.clone();
        self.saving = true;
        self.failure = None;
        cx.notify();
        cx.spawn(async move |sheet, cx| {
            let added = editing.is_none();
            let saved = cx
                .background_spawn(async move {
                    custom_harness::save(&directory, &home, &draft, editing.as_ref(), &others)
                })
                .await;
            let _ = sheet.update(cx, |sheet, cx| {
                sheet.saving = false;
                match saved {
                    Ok(harness) => cx.emit(AddHarnessEvent::Saved { harness, added }),
                    Err(SaveError::Draft(problems)) => sheet.problems = problems,
                    Err(error) => sheet.failure = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// "Saved as harnesses/<slug>.toml", once the name makes a file name.
    fn saved_as(&self, cx: &App) -> Option<String> {
        self.editing.as_ref().map_or_else(
            || custom_harness::saved_as(&self.name.read(cx).value()),
            |editing| Some(editing.saved_as()),
        )
    }

    /// The sheet's footer: where it is saved, Cancel, and Add harness (Save when editing).
    pub(crate) fn footer(sheet: &Entity<Self>, cx: &App) -> AnyElement {
        let this = sheet.read(cx);
        let saved_as = this.saved_as(cx).map(|file| copy::saved_as(&file));
        let label = if this.editing.is_some() {
            SAVE
        } else {
            ADD_HARNESS
        };
        let saving = this.saving;
        let save = sheet.clone();
        h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("add-harness-saved-as")
                    .test_support()
                    .role(Role::Note)
                    .when_some(
                        saved_as.clone(),
                        gpui::StatefulInteractiveElement::aria_label,
                    )
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .children(saved_as),
            )
            .child(
                app_button("add-harness-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
                    }),
            )
            .child(
                app_button("add-harness-save", ButtonRole::Primary)
                    .label(label)
                    .loading(saving)
                    .on_click(move |_, _, cx| save.update(cx, Self::save)),
            )
            .into_any_element()
    }

    /// A line under a field: a problem in the danger colour with its mark, or a quiet note.
    fn line(id: &'static str, text: String, problem: bool, found: bool, cx: &App) -> AnyElement {
        let color = if problem {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };
        h_flex()
            .id(id)
            .test_support()
            .role(Role::Status)
            .aria_label(text.clone())
            .items_start()
            .gap_1p5()
            .text_xs()
            .text_color(color)
            .when(problem, |line| {
                line.child(
                    Icon::new(IconName::TriangleAlert)
                        .xsmall()
                        .text_color(cx.theme().danger),
                )
            })
            .when(found, |line| {
                line.child(
                    Icon::new(IconName::Check)
                        .xsmall()
                        .text_color(cx.theme().success),
                )
            })
            .child(div().flex_1().min_w_0().child(text))
            .into_any_element()
    }

    /// One labelled field with the lines under it.
    fn field(
        label: &'static str,
        control: impl IntoElement,
        lines: Vec<AnyElement>,
        cx: &App,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .child(
                div()
                    .w(px(LABEL_WIDTH))
                    .flex_none()
                    // Lined up with the text inside the field.
                    .pt(px(6.))
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(label),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(control)
                    .children(lines),
            )
    }
}

impl gpui::Render for AddHarnessSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let folder_text = self.folder_text(cx);
        let name_line = self.problems.name.map(|problem| {
            let saved_as = self.saved_as(cx);
            Self::line(
                "add-harness-name-problem",
                copy::name_problem(problem, saved_as.as_deref()),
                true,
                false,
                cx,
            )
        });
        // A problem found by pressing Add harness; else what the last read of this text found.
        let check = self.problems.folder.clone().or_else(|| {
            self.check
                .as_ref()
                .filter(|(text, _)| *text == folder_text)
                .map(|(_, check)| check.clone())
        });
        let folder_line = check.map(|check| {
            let (text, problem) = copy::folder_status(&check, &folder_text);
            let found = matches!(check, FolderCheck::Found(count) if count > 0);
            Self::line("add-harness-folder-status", text, problem, found, cx)
        });
        let project_line = if self.problems.project_folder {
            Self::line(
                "add-harness-project-problem",
                PROJECT_FOLDER_PROBLEM.to_owned(),
                true,
                false,
                cx,
            )
        } else {
            Self::line(
                "add-harness-project-hint",
                PROJECT_HINT.to_owned(),
                false,
                false,
                cx,
            )
        };
        let choose = app_button("add-harness-choose", ButtonRole::Neutral)
            .label(CHOOSE)
            .accessibility_label(copy::CHOOSE_PROMPT)
            .on_click(cx.listener(|sheet, _, window, cx| sheet.choose_folder(window, cx)));
        v_flex()
            .id("add-harness-sheet")
            .role(Role::Group)
            .aria_label(SharedString::from(self.title()))
            .gap_4()
            // Room for the fields' focus rings, which the dialog body would clip.
            .py_1()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(SHEET_BODY),
            )
            .child(Self::field(
                NAME,
                Input::new(&self.name).aria_label(NAME),
                name_line.into_iter().collect(),
                cx,
            ))
            .child(Self::field(
                SKILLS_FOLDER,
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.folder).aria_label(SKILLS_FOLDER)),
                    )
                    .child(choose),
                folder_line.into_iter().collect(),
                cx,
            ))
            .child(Self::field(
                IN_EACH_PROJECT,
                Input::new(&self.project).aria_label(IN_EACH_PROJECT),
                vec![project_line],
                cx,
            ))
            .children(
                self.failure
                    .clone()
                    .map(|failure| Self::line("add-harness-failure", failure, true, false, cx)),
            )
    }
}

#[cfg(test)]
#[path = "add_harness_sheet_tests.rs"]
mod tests;
