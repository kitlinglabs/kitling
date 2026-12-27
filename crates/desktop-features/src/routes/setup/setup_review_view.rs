//! Setup's Review step: what turning the chosen harnesses on would do, before anything is
//! written, and which version to use where two harnesses have one name with different content.

use crate::features::harness_icons::icon as harness_icon;
use crate::features::retry::load_failed;
use crate::features::setup_undo::from_home;
use crate::routes::discover::discover_presenters::harness_names;
use crate::routes::library::library_session_controller::LibrarySessionController;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::disclosure_button;
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::muted_line;
use domain::harness::HarnessId;
use engine::setup::{
    SetupChoice, SetupFile, SetupOutcome, SetupPreview, SetupQuestion, SetupSkipped,
};
use gpui::{
    AnyElement, App, Axis, Context, Entity, FontWeight, Role, SharedString, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use gpui_base::{RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, StyledExt as _, h_flex, scroll::ScrollableElement as _,
    v_flex,
};
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use crate::features::resource_components::kind_label;

const LOADING: &str = "Checking what will change";
const LOAD_FAILED: &str = "Couldn’t check what will change";
pub(crate) const SAME_NAME: &str = "Same name, different content";
const SAME_NAME_DETAIL: &str =
    "Choose the version every harness gets. The others are saved in Version history.";
const FILE_ROW: f32 = 30.;
const FILES_SHOWN: usize = 12;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Answer {
    #[default]
    Picked,
    Version(usize),
    KeepAll,
}

enum State {
    Loading,
    Failed,
    Ready(Rc<Shown>),
}

struct Shown {
    questions: Vec<SetupQuestion>,
    summary: Vec<(Option<HarnessId>, SharedString)>,
    files: Vec<FileRow>,
}

struct FileRow {
    raw: String,
    path: SharedString,
    outcome: &'static str,
}

impl Shown {
    /// What happens at `row` with the versions chosen now.
    fn outcome(&self, row: &FileRow, answers: &[Answer]) -> &'static str {
        let Some((question, version)) =
            self.questions.iter().enumerate().find_map(|(index, it)| {
                let version = it
                    .versions
                    .iter()
                    .position(|version| version.paths.contains(&row.raw))?;
                Some((index, version))
            })
        else {
            return row.outcome;
        };
        let stays = match answers.get(question).copied().unwrap_or_default() {
            Answer::KeepAll => true,
            Answer::Picked => version == 0,
            Answer::Version(chosen) => version == chosen,
        };
        if stays { "Stays" } else { "Replaced" }
    }
}

pub(crate) struct SetupReviewView {
    library: Entity<LibrarySessionController>,
    state: State,
    answers: Vec<Answer>,
    files_open: bool,
    files_scroll: UniformListScrollHandle,
    chosen: Vec<HarnessId>,
    load: Option<Task<()>>,
}

impl SetupReviewView {
    pub(crate) fn new(library: Entity<LibrarySessionController>) -> Self {
        Self {
            library,
            state: State::Loading,
            answers: Vec::new(),
            files_open: false,
            files_scroll: UniformListScrollHandle::new(),
            chosen: Vec::new(),
            load: None,
        }
    }

    /// Works out what turning `chosen` on would do now.
    pub(crate) fn load(&mut self, chosen: Vec<HarnessId>, cx: &mut Context<Self>) {
        self.chosen.clone_from(&chosen);
        self.state = State::Loading;
        self.answers.clear();
        cx.notify();
        let library = self.library.read(cx).library_id(cx);
        let handle = cx
            .try_global::<ApplicationSupervisor>()
            .map(ApplicationSupervisor::handle);
        let (Some(library), Some(handle)) = (library, handle) else {
            self.state = State::Failed;
            return;
        };
        let home = handle.harness_home();
        let preview = handle.preview_setup(&library, chosen, cx);
        self.load = Some(cx.spawn(async move |this, cx| {
            let preview = preview.await;
            let _ = this.update(cx, |this, cx| {
                match preview {
                    Ok(preview) => this.show(preview, home.as_deref()),
                    Err(error) => {
                        tracing::warn!(%error, "couldn't work out what Setup will do");
                        this.state = State::Failed;
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(crate) fn show(&mut self, preview: SetupPreview, home: Option<&Path>) {
        self.answers = vec![Answer::Picked; preview.questions.len()];
        let mut summary = summary(&preview.files);
        summary.extend(skipped_lines(&preview.skipped));
        let mut files = preview.files;
        // What may be replaced first, then what is added, then what stays.
        files.sort_by_key(|file| match file.outcome {
            _ if preview.questions.iter().any(|question| {
                question
                    .versions
                    .iter()
                    .any(|version| version.paths.contains(&file.path))
            }) =>
            {
                0_u8
            }
            SetupOutcome::Waits => 1,
            SetupOutcome::Added => 2,
            SetupOutcome::Kept => 3,
        });
        let files = files
            .into_iter()
            .map(|file| FileRow {
                path: from_home(&file.path, home).into(),
                outcome: outcome_label(file.outcome),
                raw: file.path,
            })
            .collect();
        self.state = State::Ready(Rc::new(Shown {
            questions: preview.questions,
            summary,
            files,
        }));
    }

    /// Whether one name has versions to choose between.
    pub(crate) fn asks(&self) -> bool {
        matches!(&self.state, State::Ready(shown) if !shown.questions.is_empty())
    }

    /// The harnesses it says what turning on would do.
    pub(crate) fn chosen(&self) -> &[HarnessId] {
        &self.chosen
    }

    /// Whether it shows what will change, so that can be agreed to.
    pub(crate) const fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }

    pub(crate) fn choices(&self) -> Vec<SetupChoice> {
        let State::Ready(shown) = &self.state else {
            return Vec::new();
        };
        shown
            .questions
            .iter()
            .zip(&self.answers)
            .filter_map(|(question, answer)| match answer {
                Answer::Picked => question.use_version(0),
                Answer::Version(version) => question.use_version(*version),
                Answer::KeepAll => Some(question.keep_all()),
            })
            .collect()
    }

    fn render_summary(shown: &Shown, cx: &App) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        v_flex()
            .id("setup-review-summary")
            .test_support()
            .role(Role::List)
            .aria_label("What will change")
            .gap_2()
            .children(
                shown
                    .summary
                    .iter()
                    .enumerate()
                    .map(|(index, (harness, line))| {
                        h_flex()
                            .id(("setup-review-line", index))
                            .test_support()
                            .role(Role::ListItem)
                            .aria_label(line.clone())
                            .gap_3()
                            .items_center()
                            .child(harness.map_or_else(
                                || {
                                    Icon::new(IconName::Folder)
                                        .size_4()
                                        .text_color(cx.theme().muted_foreground)
                                        .into_any_element()
                                },
                                |harness| harness_icon(harness, is_dark).into_any_element(),
                            ))
                            .child(line.clone())
                    }),
            )
    }

    fn render_questions(&self, shown: &Shown, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .gap_2()
            .child(heading("setup-review-same-name", SAME_NAME, 2).font_semibold())
            .child(muted_line(
                "setup-review-same-name-detail",
                SAME_NAME_DETAIL,
                cx,
            ))
            .child(
                v_flex()
                    .mt_1()
                    .w_full()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(cx.theme().radius_lg)
                    .children(shown.questions.iter().enumerate().map(|(index, question)| {
                        self.render_question(index, question, cx)
                            .when(index > 0, |this| {
                                this.border_t_1().border_color(cx.theme().border)
                            })
                    })),
            )
            .into_any_element()
    }

    fn render_question(
        &self,
        index: usize,
        question: &SetupQuestion,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let answer = match self.answers.get(index).copied().unwrap_or_default() {
            Answer::Picked => Answer::Version(0),
            answer => answer,
        };
        let options = question
            .versions
            .iter()
            .enumerate()
            .map(|(version, shown)| {
                (
                    Answer::Version(version),
                    SharedString::from(version_label(&shown.harnesses)),
                )
            })
            .chain([(
                Answer::KeepAll,
                keep_all_label(question.versions.len()).into(),
            )]);
        let radios = options.enumerate().map(|(option, (value, label))| {
            choice(
                SharedString::from(format!("setup-review-version-{index}-{option}")),
                label.clone(),
                value == answer,
                false,
                cx,
            )
            .min_h(px(30.))
            .px_3()
            .flex()
            .items_center()
            .text_sm()
            .child(label)
            .on_change({
                let view = cx.weak_entity();
                move |_, _, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if let Some(answer) = this.answers.get_mut(index) {
                            *answer = value;
                            cx.notify();
                        }
                    });
                }
            })
        });
        let name = question.slug.to_string();
        v_flex()
            .w_full()
            .gap_1p5()
            .px_4()
            .py_3()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w(px(120.))
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(name.clone()),
                    )
                    .child(
                        RadioGroup::new(("setup-review-question", index))
                            .aria_label(name)
                            .axis(Axis::Horizontal)
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(radios),
                    ),
            )
            .when(answer == Answer::KeepAll, |this| {
                this.child(muted_line(
                    ("setup-review-new-names", index),
                    new_names(question),
                    cx,
                ))
            })
    }

    fn render_files(&self, shown: &Rc<Shown>, cx: &Context<Self>) -> AnyElement {
        let rows = Rc::clone(shown);
        let answers = self.answers.clone();
        let count = rows.files.len();
        #[expect(clippy::cast_precision_loss, reason = "at most a dozen rows' height")]
        let height = px(FILE_ROW * count.min(FILES_SHOWN) as f32);
        div()
            .id("setup-review-files")
            .test_support()
            .role(Role::List)
            .aria_label("Every location")
            .w_full()
            .relative()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius_lg)
            .child(
                uniform_list(
                    "setup-review-file-rows",
                    count,
                    move |range: Range<usize>, _, cx| {
                        range
                            .filter_map(|index| Some((index, rows.files.get(index)?)))
                            .map(|(index, file)| {
                                let outcome = rows.outcome(file, &answers);
                                h_flex()
                                    .id(("setup-review-file", index))
                                    .test_support()
                                    .role(Role::ListItem)
                                    .aria_label(SharedString::from(format!(
                                        "{}, {}",
                                        file.path, outcome
                                    )))
                                    .h(px(FILE_ROW))
                                    .w_full()
                                    .px_4()
                                    .gap_4()
                                    .text_sm()
                                    .items_center()
                                    .justify_between()
                                    .child(div().min_w_0().truncate().child(file.path.clone()))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(outcome),
                                    )
                            })
                            .collect::<Vec<_>>()
                    },
                )
                .track_scroll(&self.files_scroll)
                .w_full()
                .h(height),
            )
            .vertical_scrollbar(&self.files_scroll)
            .into_any_element()
    }
}

impl Render for SetupReviewView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = match &self.state {
            State::Loading => {
                return loading_panel("setup-review-loading", LOADING, cx).into_any_element();
            }
            State::Failed => {
                return load_failed(
                    "setup-review-failed",
                    LOAD_FAILED,
                    "setup-review-retry",
                    cx.listener(|this, _, _, cx| {
                        let chosen = this.chosen.clone();
                        this.load(chosen, cx);
                    }),
                )
                .into_any_element();
            }
            State::Ready(shown) => Rc::clone(shown),
        };
        v_flex()
            .w_full()
            .gap_6()
            .child(Self::render_summary(&shown, cx))
            .when(!shown.questions.is_empty(), |this| {
                this.child(self.render_questions(&shown, cx))
            })
            .when(!shown.files.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            disclosure_button(
                                "setup-review-every-file",
                                locations_label(shown.files.len()),
                                self.files_open,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.files_open = !this.files_open;
                                cx.notify();
                            })),
                        )
                        .when(self.files_open, |this| {
                            this.child(self.render_files(&shown, cx))
                        }),
                )
            })
            .into_any_element()
    }
}

const fn outcome_label(outcome: SetupOutcome) -> &'static str {
    match outcome {
        SetupOutcome::Kept => "Stays",
        SetupOutcome::Added => "New",
        SetupOutcome::Waits => "Name already used",
    }
}

/// "See all 6 locations": one item can be in several places, so this is not the item count.
fn locations_label(count: usize) -> String {
    if count == 1 {
        "See 1 location".to_owned()
    } else {
        format!("See all {count} locations")
    }
}

/// "Codex doesn’t take commands, so tidy isn’t added there", one line for each harness.
fn skipped_lines(skipped: &[SetupSkipped]) -> Vec<(Option<HarnessId>, SharedString)> {
    skipped
        .chunk_by(|left, right| left.harness == right.harness)
        .map(|skipped| {
            let harness = skipped[0].harness;
            let kinds = skipped
                .chunk_by(|left, right| left.kind == right.kind)
                .map(|items| format!("{}s", kind_label(items[0].kind).to_lowercase()))
                .collect::<Vec<_>>();
            let what = match skipped {
                [item] => format!("{} isn’t", item.name),
                items if items.len() <= 3 => {
                    let names = items
                        .iter()
                        .map(|item| item.name.as_str())
                        .collect::<Vec<_>>();
                    format!(
                        "{} aren’t",
                        crate::routes::usage::usage_presenters::join_names(&names)
                    )
                }
                items => format!("{} items aren’t", items.len()),
            };
            let line = format!(
                "{} doesn’t take {}, so {what} added there",
                runtime::harness_catalog::display_name(harness),
                kinds.join(" or "),
            );
            (Some(harness), line.into())
        })
        .collect()
}

fn items(count: usize) -> String {
    if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    }
}

/// What stays, then what each harness gets.
fn summary(files: &[SetupFile]) -> Vec<(Option<HarnessId>, SharedString)> {
    let kept = files
        .iter()
        .filter(|file| file.outcome != SetupOutcome::Added)
        .map(|file| (file.kind.wire_value(), file.name.as_str()))
        .collect::<BTreeSet<_>>()
        .len();
    let mut lines = Vec::new();
    if kept > 0 {
        let line = if kept == 1 {
            "1 item keeps its name and place".to_owned()
        } else {
            format!("{kept} items keep their names and places")
        };
        lines.push((None, line.into()));
    }
    let harnesses = files
        .iter()
        .flat_map(|file| file.harnesses.iter().copied())
        .collect::<BTreeSet<_>>();
    let added = harnesses
        .into_iter()
        .filter_map(|harness| {
            let count = files
                .iter()
                .filter(|file| {
                    file.outcome == SetupOutcome::Added && file.harnesses.contains(&harness)
                })
                .map(|file| (file.kind.wire_value(), file.name.as_str()))
                .collect::<BTreeSet<_>>()
                .len();
            (count > 0).then(|| {
                (
                    Some(harness),
                    SharedString::from(format!(
                        "{} gets {}",
                        runtime::harness_catalog::display_name(harness),
                        items(count)
                    )),
                )
            })
        })
        .collect::<Vec<_>>();
    if added.is_empty() {
        lines.push((None, "Nothing new is added to your harnesses".into()));
    }
    lines.extend(added);
    lines
}

fn version_label(harnesses: &[HarnessId]) -> String {
    if harnesses.is_empty() {
        "Use your Library’s version".to_owned()
    } else {
        format!("Use {}’s version", harness_names(harnesses))
    }
}

const fn keep_all_label(versions: usize) -> &'static str {
    if versions > 2 {
        "Keep all"
    } else {
        "Keep both"
    }
}

fn new_names(question: &SetupQuestion) -> String {
    question
        .versions
        .iter()
        .skip(1)
        .map(|version| {
            format!(
                "{}’s version becomes {} and is added to your other harnesses.",
                harness_names(&version.harnesses),
                version.slug
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use HarnessId::{Amp, ClaudeCode, Codex};
    use domain::resource::ResourceKind::Skill;
    use engine::setup::{SetupChosen, SetupVersion};

    fn file(name: &str, path: &str, harness: HarnessId, outcome: SetupOutcome) -> SetupFile {
        SetupFile {
            harnesses: vec![harness],
            kind: Skill,
            name: name.to_owned(),
            path: path.to_owned(),
            outcome,
        }
    }

    #[test]
    fn what_a_harness_does_not_take_is_said_once_for_each_harness() {
        use domain::resource::ResourceKind::{Agent, Command};
        let skipped = |harness, kind, name: &str| SetupSkipped {
            harness,
            kind,
            name: name.to_owned(),
        };
        let lines = skipped_lines(&[
            skipped(Codex, Command, "tidy"),
            skipped(Amp, Agent, "reviewer"),
            skipped(Amp, Command, "tidy"),
        ])
        .into_iter()
        .map(|(_, line)| line.to_string())
        .collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                "Codex doesn’t take commands, so tidy isn’t added there",
                "Amp doesn’t take agents or commands, so reviewer and tidy aren’t added there",
            ]
        );
    }

    #[test]
    fn a_harness_gets_an_item_in_two_places_once() {
        let files = [
            file("deploy", "/h/a/deploy", Codex, SetupOutcome::Added),
            file("deploy", "/h/b/deploy", Codex, SetupOutcome::Added),
        ];
        assert_eq!(summary(&files)[0].1.as_ref(), "Codex gets 1 item");
        assert_eq!(locations_label(files.len()), "See all 2 locations");
    }

    fn slug(slug: &str) -> domain::identifiers::ResourceSlug {
        domain::identifiers::ResourceSlug::try_new(slug).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn the_summary_counts_an_item_once_and_what_each_harness_gets() {
        let files = [
            file(
                "deploy",
                "/h/.claude/skills/deploy",
                ClaudeCode,
                SetupOutcome::Kept,
            ),
            file(
                "review",
                "/h/.claude/skills/review",
                ClaudeCode,
                SetupOutcome::Kept,
            ),
            file(
                "review",
                "/h/.agents/skills/review",
                Codex,
                SetupOutcome::Waits,
            ),
            file(
                "deploy",
                "/h/.agents/skills/deploy",
                Codex,
                SetupOutcome::Added,
            ),
        ];
        let lines = summary(&files)
            .into_iter()
            .map(|(_, line)| line.to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            lines,
            ["2 items keep their names and places", "Codex gets 1 item"]
        );
        let lines = summary(&files[..1])
            .into_iter()
            .map(|(_, line)| line.to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                "1 item keeps its name and place",
                "Nothing new is added to your harnesses"
            ]
        );
    }

    #[test]
    fn a_question_names_its_versions_and_the_new_name() {
        let question = SetupQuestion {
            kind: Skill,
            slug: slug("review"),
            versions: vec![
                SetupVersion {
                    harnesses: vec![ClaudeCode],
                    paths: vec!["/h/.claude/skills/review".into()],
                    slug: slug("review"),
                },
                SetupVersion {
                    harnesses: vec![Codex, Amp],
                    paths: vec!["/h/.agents/skills/review".into()],
                    slug: slug("review-codex"),
                },
            ],
        };
        assert_eq!(
            version_label(&question.versions[1].harnesses),
            "Use Codex and Amp’s version"
        );
        assert_eq!(
            new_names(&question),
            "Codex and Amp’s version becomes review-codex and is added to your other harnesses."
        );
        let Some(SetupChoice {
            chosen: SetupChosen::Use { path, replaces },
            ..
        }) = question.use_version(1)
        else {
            panic!("a version to use");
        };
        assert_eq!(path.as_deref(), Some("/h/.agents/skills/review"));
        assert_eq!(replaces, ["/h/.claude/skills/review"]);
    }

    #[test]
    fn a_path_is_shown_from_home() {
        let home = Some(std::path::Path::new("/Users/me"));
        assert_eq!(
            from_home("/Users/me/.claude/skills/a", home),
            "~/.claude/skills/a"
        );
        assert_eq!(from_home("/work/skills/a", home), "/work/skills/a");
    }

    struct Page {
        review: Entity<SetupReviewView>,
    }

    impl Page {
        fn new(
            shell: &Entity<crate::shell::desktop_shell::KitlingDesktop>,
            cx: &mut Context<Self>,
        ) -> Self {
            let library = shell.read(cx).library.clone();
            let review = cx.new(|_| SetupReviewView::new(library));
            let version = |harness, path: &str, name| SetupVersion {
                harnesses: vec![harness],
                paths: vec![path.to_owned()],
                slug: slug(name),
            };
            review.update(cx, |review, _| {
                review.show(
                    SetupPreview {
                        skipped: Vec::new(),
                        files: vec![file(
                            "review",
                            "/h/.agents/skills/review",
                            Codex,
                            SetupOutcome::Waits,
                        )],
                        questions: vec![SetupQuestion {
                            kind: Skill,
                            slug: slug("review"),
                            versions: vec![
                                version(ClaudeCode, "/h/.claude/skills/review", "review"),
                                version(Codex, "/h/.agents/skills/review", "review-codex"),
                            ],
                        }],
                    },
                    Some(Path::new("/h")),
                );
            });
            Self { review }
        }
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.review.clone())
        }
    }

    #[gpui::test]
    fn a_chosen_version_is_the_answer_and_every_file_opens(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::{mount, settle};
        let click = |id: &'static str, cx: &mut gpui::VisualTestContext| {
            let center =
                cx.update(|window, _| desktop_ui::rendered_node(window, id).bounds().center());
            cx.simulate_click(center, gpui::Modifiers::none());
        };
        let (_, page, cx) = mount(
            cx,
            desktop_app::navigation::Route::Skills,
            0,
            |shell, cx| Page::new(&shell, cx),
        );
        settle(cx);
        let chosen = |cx: &mut gpui::VisualTestContext| {
            page.read_with(cx, |page, cx| page.review.read(cx).choices())
                .pop()
                .map(|choice| choice.chosen)
        };
        let Some(SetupChosen::Use { path, .. }) = chosen(cx) else {
            panic!("the first version is picked");
        };
        assert_eq!(path.as_deref(), Some("/h/.claude/skills/review"));

        click("setup-review-version-0-1", cx);
        settle(cx);
        let Some(SetupChosen::Use { path, .. }) = chosen(cx) else {
            panic!("another version is used");
        };
        assert_eq!(path.as_deref(), Some("/h/.agents/skills/review"));

        click("setup-review-version-0-2", cx);
        settle(cx);
        let Some(SetupChosen::KeepAll { others }) = chosen(cx) else {
            panic!("both are kept");
        };
        assert_eq!(others[0].slug.as_str(), "review-codex");

        click("setup-review-every-file", cx);
        settle(cx);
        let row = |cx: &mut gpui::VisualTestContext| {
            crate::test_harness::label_of(("setup-review-file", 0_usize), cx)
        };
        assert_eq!(
            row(cx).as_deref(),
            Some("~/.agents/skills/review, Stays"),
            "both are kept"
        );
        click("setup-review-version-0-0", cx);
        settle(cx);
        assert_eq!(
            row(cx).as_deref(),
            Some("~/.agents/skills/review, Replaced"),
            "Claude Code's version is used"
        );
    }
}
