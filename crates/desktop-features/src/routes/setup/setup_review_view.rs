//! Setup's Review step: what turning the chosen harnesses on would do, before anything is
//! written, and which version to use where two harnesses have one name with different content.

use crate::features::retry::load_failed;
use crate::features::setup_undo::from_home;
use crate::routes::discover::discover_presenters::harness_names;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::version_history_view::{
    DiffListing, DiffRows, render_changes_to_fit,
};
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::disclosure_button;
use desktop_ui::primitives::controls::indicated_choice;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::muted_line;
use domain::harness::HarnessId;
use domain::identifiers::ResourceSlug;
use domain::resource::ResourceKind;
use engine::setup::{
    SetupChoice, SetupFile, SetupOutcome, SetupPreview, SetupQuestion, SetupSkipped,
};
use gpui::{
    AnyElement, App, Axis, Context, Entity, FontWeight, Role, SharedString, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use gpui_base::{RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, StyledExt as _, h_flex, scroll::ScrollableElement as _, tooltip::Tooltip,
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
const SEE_DIFFERENCES: &str = "See what differs";
const FILE_ROW: f32 = 30.;
const FILES_SHOWN: usize = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Answer {
    Version(usize),
    KeepAll,
}

impl Default for Answer {
    fn default() -> Self {
        Self::Version(0)
    }
}

/// An answer by the places it is about, so it is found again when the check runs once more.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Remembered {
    /// The places of the version to use.
    Version(Vec<String>),
    KeepAll,
}

enum State {
    Loading,
    Failed,
    Ready(Rc<Shown>),
}

struct Shown {
    questions: Vec<SetupQuestion>,
    /// What changes in one line, then what is worth knowing about it.
    summary: Vec<SharedString>,
    files: Vec<FileRow>,
    /// What each question's versions are called, beside `questions`.
    versions: Vec<Vec<VersionLabel>>,
    /// What each question's other versions change in its first one, titled.
    changes: Vec<Vec<(SharedString, DiffListing)>>,
}

/// How one version is told from the others: the harnesses that have it, or its place where they
/// don't tell it apart, then when it was last edited. Its place is its tooltip.
struct VersionLabel {
    title: SharedString,
    place: SharedString,
    detail: SharedString,
}

struct FileRow {
    raw: String,
    path: SharedString,
    outcome: Outcome,
}

impl Shown {
    /// What happens at `row` with the versions chosen now.
    fn outcome(&self, row: &FileRow, answers: &[Answer]) -> Outcome {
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
            Answer::Version(chosen) => version == chosen,
        };
        if stays {
            Outcome::Stays
        } else {
            Outcome::Replaced
        }
    }

    /// The locations with the versions chosen now: those that change, then those that stay, each
    /// under its label.
    fn rows(&self, answers: &[Answer]) -> Vec<Row> {
        let (changed, stay): (Vec<_>, Vec<_>) = self
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| (index, self.outcome(file, answers)))
            .partition(|(_, outcome)| outcome.changes());
        [
            (
                "setup-review-changing",
                changed_label(changed.len()),
                changed,
            ),
            ("setup-review-staying", stay_label(stay.len()), stay),
        ]
        .into_iter()
        .filter(|(_, _, files)| !files.is_empty())
        .flat_map(|(id, label, files)| {
            std::iter::once(Row::Label(id, label.into())).chain(
                files
                    .into_iter()
                    .map(|(index, outcome)| Row::File(index, outcome)),
            )
        })
        .collect()
    }
}

/// A line of the locations list.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Row {
    Label(&'static str, SharedString),
    /// The file at this place in [`Shown::files`].
    File(usize, Outcome),
}

/// What Setup does to one location.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
    Stays,
    New,
    /// The person's own file has the name, so it stays and nothing is delivered there yet.
    NameTaken,
    Replaced,
}

impl Outcome {
    const fn of(outcome: SetupOutcome) -> Self {
        match outcome {
            SetupOutcome::Kept => Self::Stays,
            SetupOutcome::Added => Self::New,
            SetupOutcome::Waits => Self::NameTaken,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Stays => "Stays",
            Self::New => "New",
            Self::NameTaken => "Name already used",
            Self::Replaced => "Replaced",
        }
    }

    const fn changes(self) -> bool {
        matches!(self, Self::New | Self::Replaced)
    }
}

pub(crate) struct SetupReviewView {
    library: Entity<LibrarySessionController>,
    state: State,
    answers: Vec<Answer>,
    /// The answers given before the check ran again, by item.
    remembered: Vec<(ResourceKind, ResourceSlug, Remembered)>,
    /// The questions whose differences show.
    compared: BTreeSet<usize>,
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
            remembered: Vec::new(),
            compared: BTreeSet::new(),
            files_open: false,
            files_scroll: UniformListScrollHandle::new(),
            chosen: Vec::new(),
            load: None,
        }
    }

    /// Works out what turning `chosen` on would do now.
    pub(crate) fn load(&mut self, chosen: Vec<HarnessId>, cx: &mut Context<Self>) {
        self.chosen.clone_from(&chosen);
        self.remember_answers();
        self.state = State::Loading;
        self.compared.clear();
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
                    Ok(preview) => this.show(
                        preview,
                        home.as_deref(),
                        crate::features::relative_time::local_now(cx),
                    ),
                    Err(error) => {
                        tracing::warn!(%error, "couldn't work out what Setup will do");
                        this.state = State::Failed;
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Keeps the answers shown now, so going Back and on again asks nothing twice.
    fn remember_answers(&mut self) {
        let State::Ready(shown) = &self.state else {
            return;
        };
        self.remembered = shown
            .questions
            .iter()
            .zip(&self.answers)
            .map(|(question, answer)| {
                let remembered = match answer {
                    Answer::KeepAll => Remembered::KeepAll,
                    Answer::Version(version) => Remembered::Version(
                        question
                            .versions
                            .get(*version)
                            .map_or_default(|version| version.paths.clone()),
                    ),
                };
                (question.kind, question.slug.clone(), remembered)
            })
            .collect();
    }

    /// The answer given to `question` before, while the version it chose is still offered;
    /// otherwise the suggested one.
    fn answer_to(&self, question: &SetupQuestion) -> Answer {
        self.remembered
            .iter()
            .find(|(kind, slug, _)| *kind == question.kind && *slug == question.slug)
            .and_then(|(_, _, remembered)| match remembered {
                Remembered::KeepAll => Some(Answer::KeepAll),
                Remembered::Version(paths) => question
                    .versions
                    .iter()
                    .position(|version| {
                        version.paths == *paths
                            || version.paths.iter().any(|path| paths.contains(path))
                    })
                    .map(Answer::Version),
            })
            .unwrap_or(Answer::Version(question.suggested))
    }

    pub(crate) fn show(
        &mut self,
        preview: SetupPreview,
        home: Option<&Path>,
        now: chrono::DateTime<chrono::Local>,
    ) {
        self.answers = preview
            .questions
            .iter()
            .map(|question| self.answer_to(question))
            .collect();
        let mut summary = summary(&preview.files, preview.library_items);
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
                outcome: Outcome::of(file.outcome),
                raw: file.path,
            })
            .collect();
        // A version's paths are resolved, so a home behind a symbolic link is resolved as well.
        let resolved = home.map(|home| home.canonicalize().unwrap_or_else(|_| home.to_path_buf()));
        let versions = preview
            .questions
            .iter()
            .map(|question| version_labels(question, resolved.as_deref(), now))
            .collect::<Vec<_>>();
        let changes = preview
            .questions
            .iter()
            .zip(&versions)
            .map(|(question, labels)| compared_versions(question, labels))
            .collect();
        self.state = State::Ready(Rc::new(Shown {
            versions,
            changes,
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
                Answer::Version(version) => question.use_version(*version),
                Answer::KeepAll => Some(question.keep_all()),
            })
            .collect()
    }

    fn render_summary(shown: &Shown, cx: &App) -> impl IntoElement {
        v_flex()
            .id("setup-review-summary")
            .test_support()
            .role(Role::List)
            .aria_label("What will change")
            .gap_1()
            .children(shown.summary.iter().enumerate().map(|(index, line)| {
                div()
                    .id(("setup-review-line", index))
                    .test_support()
                    .role(Role::ListItem)
                    .aria_label(line.clone())
                    .when(index > 0, |note| {
                        note.text_sm().text_color(cx.theme().muted_foreground)
                    })
                    .child(line.clone())
            }))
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
                    .w_full()
                    .children(shown.questions.iter().enumerate().map(|(index, question)| {
                        self.render_question(index, question, shown, cx)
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
        shown: &Shown,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let answer = self.answers.get(index).copied().unwrap_or_default();
        let labels = shown.versions.get(index).map_or(&[][..], Vec::as_slice);
        let options = labels
            .iter()
            .enumerate()
            .map(|(version, label)| {
                (
                    Answer::Version(version),
                    label.title.clone(),
                    Some(label.detail.clone()),
                    Some(label.place.clone()),
                )
            })
            .chain([(
                Answer::KeepAll,
                keep_all_label(question.versions.len()).into(),
                None,
                None,
            )]);
        let radios = options
            .enumerate()
            .map(|(option, (value, title, detail, place))| {
                let label = detail.as_ref().map_or_else(
                    || title.clone(),
                    |detail| SharedString::from(format!("{title}, {detail}")),
                );
                indicated_choice(
                    SharedString::from(format!("setup-review-version-{index}-{option}")),
                    label,
                    value == answer,
                    false,
                    cx,
                )
                .w_full()
                .min_h(px(36.))
                .px_3()
                .py_1p5()
                .flex()
                .items_center()
                .gap_3()
                .text_sm()
                .child(
                    render_option_text(title, detail, cx)
                        .id(SharedString::from(format!(
                            "setup-review-place-{index}-{option}"
                        )))
                        .when_some(place, |text, place| {
                            text.tooltip(move |window, cx| {
                                Tooltip::new(place.clone()).build(window, cx)
                            })
                        }),
                )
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
            .gap_2()
            .py_3()
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(name.clone()),
            )
            .child(
                RadioGroup::new(("setup-review-question", index))
                    .aria_label(name.clone())
                    .axis(Axis::Vertical)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(radios),
            )
            .when(answer == Answer::KeepAll, |this| {
                this.child(muted_line(
                    ("setup-review-new-names", index),
                    new_names(question, labels),
                    cx,
                ))
            })
            .children(self.render_compare(index, &name, shown, cx))
    }

    /// "See what differs", and once open what each other version changes in the first one.
    fn render_compare(
        &self,
        index: usize,
        name: &str,
        shown: &Shown,
        cx: &Context<Self>,
    ) -> Option<gpui::Div> {
        let listings = shown
            .changes
            .get(index)
            .filter(|listings| !listings.is_empty())?;
        let open = self.compared.contains(&index);
        Some(
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    h_flex().child(
                        disclosure_button(
                            ("setup-review-compare", index),
                            SEE_DIFFERENCES,
                            open,
                            cx,
                        )
                        .accessibility_label(format!("{SEE_DIFFERENCES} in {name}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.compared.remove(&index) {
                                this.compared.insert(index);
                            }
                            cx.notify();
                        })),
                    ),
                )
                .when(open, |this| {
                    this.children(listings.iter().enumerate().map(|(at, (title, listing))| {
                        v_flex()
                            .id(SharedString::from(format!(
                                "setup-review-changes-{index}-{at}"
                            )))
                            .w_full()
                            .gap_2()
                            .child(muted_line("setup-review-compared", title.clone(), cx))
                            .child(render_changes_to_fit(listing, cx))
                    }))
                }),
        )
    }

    fn render_files(&self, shown: &Rc<Shown>, cx: &Context<Self>) -> AnyElement {
        let shown = Rc::clone(shown);
        let rows = shown.rows(&self.answers);
        let count = rows.len();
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
                            .filter_map(|row| match rows.get(row)? {
                                Row::Label(id, label) => Some(
                                    heading(*id, label.clone(), 2)
                                        .h(px(FILE_ROW))
                                        .w_full()
                                        .px_4()
                                        .flex()
                                        .items_center()
                                        .text_sm()
                                        .font_medium()
                                        .into_any_element(),
                                ),
                                Row::File(index, outcome) => {
                                    let (index, outcome) = (*index, outcome.label());
                                    let file = shown.files.get(index)?;
                                    Some(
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
                                            .child(
                                                div().min_w_0().truncate().child(file.path.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(outcome),
                                            )
                                            .into_any_element(),
                                    )
                                }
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

/// "See all 6 locations": one item can be in several places, so this is not the item count.
fn locations_label(count: usize) -> String {
    if count == 1 {
        "See 1 location".to_owned()
    } else {
        format!("See all {count} locations")
    }
}

fn changed_label(count: usize) -> String {
    if count == 1 {
        "1 location changes".to_owned()
    } else {
        format!("{count} locations change")
    }
}

fn stay_label(count: usize) -> String {
    if count == 1 {
        "1 location stays as it is".to_owned()
    } else {
        format!("{count} locations stay as they are")
    }
}

/// "Codex doesn’t take commands, so tidy isn’t added there", one line for each harness.
fn skipped_lines(skipped: &[SetupSkipped]) -> Vec<SharedString> {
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
                    format!("{} aren’t", crate::presenters::join_names(&names))
                }
                items => format!("{} items aren’t", items.len()),
            };
            format!(
                "{} doesn’t take {}, so {what} added there",
                runtime::harness_catalog::display_name(harness),
                kinds.join(" or "),
            )
            .into()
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

fn render_option_text(
    title: SharedString,
    detail: Option<SharedString>,
    cx: &gpui::App,
) -> gpui::Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().truncate().child(title))
        .children(detail.map(|detail| {
            div()
                .truncate()
                .text_xs()
                .font_weight(FontWeight::NORMAL)
                .text_color(cx.theme().muted_foreground)
                .child(detail)
        }))
}

/// One line for what the Library will hold and what each harness gets, then what stays.
fn summary(files: &[SetupFile], library_items: usize) -> Vec<SharedString> {
    let kept = Counted::of(
        files
            .iter()
            .filter(|file| file.outcome != SetupOutcome::Added),
    );
    let harnesses = files
        .iter()
        .flat_map(|file| file.harnesses.iter().copied())
        .collect::<BTreeSet<_>>();
    let added = harnesses
        .into_iter()
        .map(|harness| {
            let counted = Counted::of(files.iter().filter(|file| {
                file.outcome == SetupOutcome::Added && file.harnesses.contains(&harness)
            }));
            (runtime::harness_catalog::display_name(harness), counted)
        })
        .filter(|(_, counted)| counted.label().is_some())
        .collect::<Vec<_>>();
    let mut headline = Vec::new();
    if library_items > kept.items {
        headline.push(format!("Your Library will have {}", items(library_items)));
    }
    headline.push(gets_line(&added));
    let mut lines = vec![headline.join(". ").into()];
    if let Some(label) = kept.label() {
        let line = if kept.is_one() {
            format!("{label} already in your harnesses stays where it is")
        } else {
            format!("{label} already in your harnesses stay where they are")
        };
        lines.push(capitalized(&line).into());
    }
    lines
}

/// "Claude Code gets 10 and Codex gets 8, each with your global instructions".
fn gets_line(added: &[(&'static str, Counted)]) -> String {
    let all_alike = added.len() > 1
        && added
            .iter()
            .all(|(_, counted)| counted.items > 0 && counted.instructions);
    let gets = added
        .iter()
        .filter_map(|(harness, counted)| {
            Some(if all_alike {
                format!("{harness} gets {}", counted.items)
            } else {
                format!("{harness} gets {}", counted.label()?)
            })
        })
        .collect::<Vec<_>>();
    if gets.is_empty() {
        return "Nothing new is added to your harnesses".to_owned();
    }
    let gets = crate::presenters::join_names(&gets);
    if all_alike {
        format!("{gets}, each with your global instructions")
    } else {
        gets
    }
}

/// Files as the Library counts them: global instructions have a page of their own, so they are
/// named apart from the items, each of which counts once however many places have it.
struct Counted {
    items: usize,
    instructions: bool,
}

impl Counted {
    fn of<'a>(files: impl Iterator<Item = &'a SetupFile>) -> Self {
        let (instructions, items) = files
            .map(|file| (file.kind, file.name.as_str()))
            .partition::<Vec<_>, _>(|(kind, _)| *kind == ResourceKind::Instruction);
        Self {
            items: items
                .into_iter()
                .map(|(kind, name)| (kind.wire_value(), name))
                .collect::<BTreeSet<_>>()
                .len(),
            instructions: !instructions.is_empty(),
        }
    }

    const fn is_one(&self) -> bool {
        self.items == 1 && !self.instructions
    }

    /// "10 items and your global instructions"; `None` for nothing.
    fn label(&self) -> Option<String> {
        const INSTRUCTIONS: &str = "your global instructions";
        match (self.items, self.instructions) {
            (0, false) => None,
            (0, true) => Some(INSTRUCTIONS.to_owned()),
            (count, false) => Some(items(count)),
            (count, true) => Some(format!("{} and {INSTRUCTIONS}", items(count))),
        }
    }
}

fn capitalized(line: &str) -> String {
    let mut chars = line.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// One label for each version of `question`: no two can read the same, since no two are in one
/// place. A harness that loads more than one of them says nothing about which is which, so it is
/// left out.
fn version_labels(
    question: &SetupQuestion,
    home: Option<&Path>,
    now: chrono::DateTime<chrono::Local>,
) -> Vec<VersionLabel> {
    let newest = question
        .versions
        .iter()
        .filter_map(|version| version.edited_at_ms)
        .max()
        .filter(|newest| {
            question
                .versions
                .iter()
                .filter(|version| version.edited_at_ms == Some(*newest))
                .count()
                == 1
        });
    question
        .versions
        .iter()
        .enumerate()
        .map(|(index, version)| {
            let only_here = version
                .harnesses
                .iter()
                .copied()
                .filter(|harness| {
                    question
                        .versions
                        .iter()
                        .enumerate()
                        .all(|(other, version)| {
                            other == index || !version.harnesses.contains(harness)
                        })
                })
                .collect::<Vec<_>>();
            let place = SharedString::from(place_label(&version.paths, home));
            let title = if only_here.is_empty() {
                place.clone()
            } else {
                harness_names(&only_here).into()
            };
            let mut details = Vec::new();
            if let Some(edited) = version
                .edited_at_ms
                .and_then(chrono::DateTime::from_timestamp_millis)
            {
                details.push(format!(
                    "Edited {}",
                    crate::routes::resources::version_history::parsed_version_date_label(
                        edited.fixed_offset(),
                        now
                    )
                ));
                if version.edited_at_ms == newest {
                    details.push("newest".to_owned());
                }
            }
            VersionLabel {
                title,
                place,
                detail: details.join(", ").into(),
            }
        })
        .collect()
}

/// "~/.agents/skills/review and 2 more places".
fn place_label(paths: &[String], home: Option<&Path>) -> String {
    match paths {
        [] => "In your Library".to_owned(),
        [path] => from_home(path, home),
        [path, others @ ..] => format!(
            "{} and {} more {}",
            from_home(path, home),
            others.len(),
            if others.len() == 1 { "place" } else { "places" }
        ),
    }
}

/// What each other version of `question` changes in the first one, under a line naming both.
fn compared_versions(
    question: &SetupQuestion,
    labels: &[VersionLabel],
) -> Vec<(SharedString, DiffListing)> {
    let Some(first) = labels.first() else {
        return Vec::new();
    };
    question
        .versions
        .iter()
        .zip(labels)
        .filter_map(|(version, label)| {
            let changes = version.changes.as_ref()?;
            Some((
                format!("{} compared with {}", label.title, first.title).into(),
                DiffListing::new(DiffRows::build(changes, &[])),
            ))
        })
        .collect()
}

const fn keep_all_label(versions: usize) -> &'static str {
    if versions > 2 {
        "Keep all"
    } else {
        "Keep both"
    }
}

fn new_names(question: &SetupQuestion, labels: &[VersionLabel]) -> String {
    question
        .versions
        .iter()
        .zip(labels)
        .skip(1)
        .map(|(version, label)| {
            format!(
                "The one in {} becomes {} and is added to your other harnesses.",
                label.title, version.slug
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use HarnessId::{Amp, ClaudeCode, Codex, Cursor};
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
    fn locations_that_change_come_first_under_their_own_count() {
        let question = review_question();
        let [stays, taken, added] = [
            ("/h/a", SetupOutcome::Kept),
            ("/h/b", SetupOutcome::Waits),
            ("/h/c", SetupOutcome::Added),
        ]
        .map(|(path, outcome)| FileRow {
            raw: path.to_owned(),
            path: path.into(),
            outcome: Outcome::of(outcome),
        });
        let asked = FileRow {
            raw: "/h/.claude/skills/review".to_owned(),
            path: "~/.claude/skills/review".into(),
            outcome: Outcome::NameTaken,
        };
        let shown = Shown {
            questions: vec![question],
            summary: Vec::new(),
            files: vec![asked, stays, taken, added],
            versions: Vec::new(),
            changes: Vec::new(),
        };
        assert_eq!(
            shown.rows(&[Answer::Version(1)]),
            [
                Row::Label("setup-review-changing", "2 locations change".into()),
                Row::File(0, Outcome::Replaced),
                Row::File(3, Outcome::New),
                Row::Label(
                    "setup-review-staying",
                    "2 locations stay as they are".into()
                ),
                Row::File(1, Outcome::Stays),
                Row::File(2, Outcome::NameTaken),
            ]
        );
        assert_eq!(
            shown.rows(&[Answer::Version(0)])[..2],
            [
                Row::Label("setup-review-changing", "1 location changes".into()),
                Row::File(3, Outcome::New),
            ],
            "the answer moves the file to what stays"
        );
        assert_eq!(stay_label(1), "1 location stays as it is");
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
        ]);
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
        assert_eq!(summary(&files, 0)[0].as_ref(), "Codex gets 1 item");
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
        assert_eq!(
            summary(&files, 2),
            [
                "Codex gets 1 item",
                "2 items already in your harnesses stay where they are"
            ]
        );
        assert_eq!(
            summary(&files[..1], 1),
            [
                "Nothing new is added to your harnesses",
                "1 item already in your harnesses stays where it is"
            ]
        );
    }

    /// The Library's total leaves them out, so a harness's count does too.
    #[test]
    fn global_instructions_are_named_apart_from_the_items() {
        let at = |name: &str, kind, outcome| SetupFile {
            kind,
            ..file(name, &format!("/h/{name}"), ClaudeCode, outcome)
        };
        assert_eq!(
            summary(
                &[
                    at("review", Skill, SetupOutcome::Added),
                    at("deploy", Skill, SetupOutcome::Added),
                    at("CLAUDE.md", ResourceKind::Instruction, SetupOutcome::Added),
                ],
                2
            ),
            [
                "Your Library will have 2 items. Claude Code gets 2 items and your global instructions",
            ]
        );
        let shared = |name: &str, kind| SetupFile {
            harnesses: vec![ClaudeCode, Codex],
            ..at(name, kind, SetupOutcome::Added)
        };
        assert_eq!(
            summary(
                &[
                    at("tidy", Skill, SetupOutcome::Added),
                    shared("review", Skill),
                    shared("instructions", ResourceKind::Instruction),
                ],
                2
            ),
            [
                "Your Library will have 2 items. Claude Code gets 2 and Codex gets 1, each with \
                 your global instructions",
            ]
        );
        assert_eq!(
            summary(
                &[at(
                    "CLAUDE.md",
                    ResourceKind::Instruction,
                    SetupOutcome::Kept
                )],
                0
            ),
            [
                "Nothing new is added to your harnesses",
                "Your global instructions already in your harnesses stay where they are"
            ]
        );
    }

    #[test]
    fn the_library_total_counts_what_plugins_add() {
        let files = [file(
            "deploy",
            "/h/.claude/skills/deploy",
            ClaudeCode,
            SetupOutcome::Kept,
        )];
        assert_eq!(
            summary(&files, 5)[0].as_ref(),
            "Your Library will have 5 items. Nothing new is added to your harnesses"
        );
    }

    fn version(
        harnesses: &[HarnessId],
        paths: &[&str],
        name: &str,
        edited_at_ms: Option<i64>,
    ) -> SetupVersion {
        SetupVersion {
            harnesses: harnesses.to_vec(),
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            slug: slug(name),
            edited_at_ms,
            changes: None,
        }
    }

    /// `review` in Claude Code's folder and, edited later, in the shared one.
    fn review_question() -> SetupQuestion {
        const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
        SetupQuestion {
            kind: Skill,
            slug: slug("review"),
            versions: vec![
                version(
                    &[ClaudeCode, Cursor],
                    &["/h/.claude/skills/review"],
                    "review",
                    Some(0),
                ),
                version(
                    &[Codex, Amp, Cursor],
                    &["/h/.agents/skills/review", "/h/.config/amp/skills/review"],
                    "review-codex",
                    Some(40 * DAY_MS),
                ),
            ],
            suggested: 1,
        }
    }

    #[test]
    fn versions_are_told_apart_by_harness_and_one_that_loads_both_is_left_out() {
        let now = chrono::DateTime::from_timestamp_millis(100 * 24 * 60 * 60 * 1_000)
            .unwrap_or_default()
            .with_timezone(&chrono::Local);
        let question = review_question();
        let labels = version_labels(&question, Some(Path::new("/h")), now);
        let places = labels
            .iter()
            .map(|label| label.place.as_ref())
            .collect::<Vec<_>>();
        assert_eq!(
            places,
            [
                "~/.claude/skills/review",
                "~/.agents/skills/review and 1 more place"
            ]
        );
        assert_eq!(labels[0].title.as_ref(), "Claude Code");
        assert!(labels[0].detail.starts_with("Edited "));
        assert!(!labels[0].detail.contains("newest"));
        assert_eq!(labels[1].title.as_ref(), "Codex and Amp");
        assert!(labels[1].detail.starts_with("Edited "));
        assert!(labels[1].detail.ends_with(", newest"));
        assert_eq!(
            new_names(&question, &labels),
            "The one in Codex and Amp becomes review-codex and is added to your other harnesses."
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
        fn show(review: &mut SetupReviewView) {
            review.show(
                SetupPreview {
                    files: vec![file(
                        "review",
                        "/h/.agents/skills/review",
                        Codex,
                        SetupOutcome::Waits,
                    )],
                    questions: vec![review_question()],
                    ..SetupPreview::default()
                },
                Some(Path::new("/h")),
                chrono::Local::now(),
            );
        }

        fn new(
            shell: &Entity<crate::shell::desktop_shell::KitlingDesktop>,
            cx: &mut Context<Self>,
        ) -> Self {
            let library = shell.read(cx).library.clone();
            let review = cx.new(|_| SetupReviewView::new(library));
            review.update(cx, |review, _| Self::show(review));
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
            panic!("the suggested version is picked");
        };
        assert_eq!(path.as_deref(), Some("/h/.agents/skills/review"));

        click("setup-review-version-0-0", cx);
        settle(cx);
        let Some(SetupChosen::Use { path, .. }) = chosen(cx) else {
            panic!("another version is used");
        };
        assert_eq!(path.as_deref(), Some("/h/.claude/skills/review"));
        // Back, then on again: the check runs once more.
        let again = |cx: &mut gpui::VisualTestContext| {
            page.update(cx, |page, cx| {
                page.review.update(cx, |review, cx| {
                    review.load(Vec::new(), cx);
                    Page::show(review);
                    cx.notify();
                });
            });
            settle(cx);
        };
        again(cx);
        let Some(SetupChosen::Use { path, .. }) = chosen(cx) else {
            panic!("the chosen version is still used");
        };
        assert_eq!(path.as_deref(), Some("/h/.claude/skills/review"));

        click("setup-review-version-0-2", cx);
        settle(cx);
        let Some(SetupChosen::KeepAll { others }) = chosen(cx) else {
            panic!("both are kept");
        };
        assert_eq!(others[0].slug.as_str(), "review-codex");
        again(cx);
        assert!(
            matches!(chosen(cx), Some(SetupChosen::KeepAll { .. })),
            "both are still kept"
        );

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
        let label = |id: &'static str, cx: &mut gpui::VisualTestContext| {
            crate::test_harness::label_of(id, cx)
        };
        assert!(!crate::test_harness::drawn("setup-review-changing", cx));
        assert_eq!(label("setup-review-staying", cx), Some(stay_label(1)));
        click("setup-review-version-0-0", cx);
        settle(cx);
        assert_eq!(label("setup-review-changing", cx), Some(changed_label(1)));
        assert_eq!(
            row(cx).as_deref(),
            Some("~/.agents/skills/review, Replaced"),
            "Claude Code's version is used"
        );
    }
}
