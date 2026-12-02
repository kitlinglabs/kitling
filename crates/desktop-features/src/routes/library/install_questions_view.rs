//! The one dialog adding opens when it has something to decide, for one source or a batch of
//! plugins (a move into Kitling, Setup's chosen plugins).
//!
//! One source: under the title, a line says where it comes from and how much it adds. "Tool
//! access" names the tools its members want to run without asking (the first few, Show all for
//! the rest) with one checkbox, off by default, to let them. "You already have skills with these
//! names" asks Keep yours (the default) or Replace for each taken name; a name that cannot be
//! replaced says it keeps yours and why.
//!
//! A batch: a line counts the plugins and how many have something to decide. A name more than
//! one plugin brings is asked once ("From a" or "From b", or Keep yours). Then a section per
//! plugin that asks something, under the plugin's name as a heading, with the same questions
//! and, when it asks about several names, Keep all mine and Replace all. The plugins that ask
//! nothing are one collapsed line.
//!
//! Cancel installs nothing; Add installs with the answers. Return adds and Escape cancels, as in
//! the app's other dialogs. The questions scroll; Cancel and Add stay below them.
//!
//! A batch the person just chose (Move into Kitling) opens this dialog before its plugins are
//! read ([`ReviewSheet`]): it says "Reading 7 of 19 plugins…" with Add busy and Cancel live,
//! then shows the questions in place.

use super::install_questions_presenters::{
    ADD, BatchAnswers, BatchQuestions, BatchSection, KEEP_ALL_MINE, REPLACE, REPLACE_ALL,
    SHARED_NOTE, SHOW_ALL, SHOW_FEWER, TOOL_ACCESS, keeping_yours, name_options, names_heading,
    quiet_line, quiet_names, replace_note, shared_heading,
};
use crate::routes::library::add_from_git::CANCEL;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::feedback::loading_panel;
use domain::trust::visible_text;
use engine::one_click::MemberClash;
use gpui::{
    AnyElement, App, Axis, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, Render,
    Role, SharedString, Window, div, prelude::*, px,
};
use gpui_base::{RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, checkbox::Checkbox, h_flex,
    separator::Separator, v_flex,
};
use std::collections::BTreeSet;
use std::rc::Rc;

/// What Add runs, with the person's answers.
pub(crate) type AddAction = Rc<dyn Fn(&BatchAnswers, &mut Window, &mut App)>;
/// What Cancel runs.
pub(crate) type CancelAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// The dialog's body: what is added, the questions and the answers so far. Its
/// [`InstallQuestionsFooter`] holds Cancel and Add.
pub(crate) struct BatchInstallQuestionsView {
    questions: BatchQuestions,
    answers: BatchAnswers,
    /// The sections whose Show all lists every tool.
    all_tools: BTreeSet<usize>,
    /// Whether the line for the plugins that ask nothing names them.
    quiet_open: bool,
    on_add: AddAction,
    on_cancel: CancelAction,
    focus: FocusHandle,
}

impl BatchInstallQuestionsView {
    pub(crate) fn new(
        questions: BatchQuestions,
        on_add: AddAction,
        on_cancel: CancelAction,
        cx: &Context<Self>,
    ) -> Self {
        Self {
            answers: BatchAnswers::new(&questions),
            questions,
            all_tools: BTreeSet::new(),
            quiet_open: false,
            on_add,
            on_cancel,
            focus: cx.focus_handle(),
        }
    }

    /// The person's answers so far.
    pub(crate) const fn answers(&self) -> &BatchAnswers {
        &self.answers
    }

    /// The id of `base` in `section`: as it always was for one source, numbered by section in
    /// a batch, where every section has one.
    fn id(&self, base: &'static str, section: usize) -> ElementId {
        if self.questions.single() {
            base.into()
        } else {
            (base, section).into()
        }
    }

    /// A section's own headings: under the plugin's heading in a batch.
    const fn level(&self) -> usize {
        if self.questions.single() { 3 } else { 4 }
    }

    fn tool_access(
        &self,
        index: usize,
        section: &BatchSection,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let access = section.access.as_ref()?;
        let allowed = self
            .answers
            .sections
            .get(index)
            .is_some_and(|answers| answers.allow_permissions);
        let label = access.allow_label();
        let open = self.all_tools.contains(&index);
        let tools = access.tools_line().map(|line| {
            let hidden = access.hidden();
            h_flex()
                .items_start()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .id(self.id("install-questions-tools", index))
                        .test_support()
                        .role(Role::Label)
                        .aria_label(line.clone())
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .child(line),
                )
                .when(hidden > 0, |this| {
                    this.child(
                        app_button(
                            self.id("install-questions-show-all", index),
                            ButtonRole::Neutral,
                        )
                        .label(if open { SHOW_FEWER } else { SHOW_ALL })
                        .aria_expanded(open)
                        .flex_none()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.all_tools.remove(&index) {
                                this.all_tools.insert(index);
                            }
                            cx.notify();
                        })),
                    )
                })
        });
        let all = (open && access.hidden() > 0).then(|| {
            let all = access.all_tools();
            div()
                .id(self.id("install-questions-all-tools", index))
                .test_support()
                .role(Role::Label)
                .aria_label(all.clone())
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(all)
        });
        let other = access
            .other_line()
            .map(|line| muted(self.id("install-questions-other", index), line, cx));
        let unreadable = access
            .unreadable_line()
            .map(|line| muted(self.id("install-questions-unreadable", index), line, cx));
        let allow = Checkbox::new(self.id("install-questions-allow", index))
            .small()
            .checked(allowed)
            .label(label)
            .accessibility_label(label)
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(access.allow_help()),
            )
            .p_3()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius_lg)
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                if let Some(answers) = this.answers.sections.get_mut(index) {
                    answers.allow_permissions = *checked;
                }
                cx.notify();
            }));
        let mut body: Vec<AnyElement> = Vec::new();
        body.extend(tools.map(IntoElement::into_any_element));
        body.extend(all.map(IntoElement::into_any_element));
        body.extend(other);
        body.extend(unreadable);
        body.push(allow.into_any_element());
        Some(section_group(
            self.id("install-questions-permissions", index),
            self.id("install-questions-permissions-heading", index),
            self.level(),
            TOOL_ACCESS.to_owned(),
            body,
            cx,
        ))
    }

    /// The taken names of the install at `index`, whose rows are numbered from `first` across
    /// the dialog.
    fn names(
        &self,
        index: usize,
        section: &BatchSection,
        first: usize,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let clashes: Vec<&MemberClash> = section.questions.name_questions().collect();
        if clashes.is_empty() {
            return None;
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        for (offset, clash) in clashes.iter().enumerate() {
            if offset > 0 {
                rows.push(Separator::horizontal().into_any_element());
            }
            rows.push(self.name_row(index, first + offset, clash, cx));
        }
        let mut body = vec![bordered(rows, cx)];
        body.extend(
            replace_note(&clashes)
                .map(|note| muted(self.id("install-questions-replace-note", index), note, cx)),
        );
        Some(section_group(
            self.id("install-questions-names", index),
            self.id("install-questions-names-heading", index),
            self.level(),
            names_heading(&clashes),
            body,
            cx,
        ))
    }

    /// One taken name of the install at `section`, the `index`th of the dialog: the name, then
    /// Keep yours and Replace as a radio group named by it, or that it keeps yours when it
    /// cannot be replaced.
    fn name_row(
        &self,
        section: usize,
        index: usize,
        clash: &MemberClash,
        cx: &Context<Self>,
    ) -> AnyElement {
        let name = visible_text(&clash.name);
        let row = name_line(("install-questions-name", index), name.clone());
        if let Some(keeping) = keeping_yours(clash) {
            return row
                .child(muted(("install-questions-keeping", index), keeping, cx))
                .into_any_element();
        }
        let replace = self
            .answers
            .sections
            .get(section)
            .is_some_and(|answers| answers.replace.contains(&clash.upstream_path));
        let radios = name_options(clash)
            .iter()
            .enumerate()
            .map(|(option, text)| {
                let value = *text == REPLACE;
                let path = clash.upstream_path.clone();
                let view = cx.weak_entity();
                radio(
                    ("install-questions-clash-option", index * 2 + option),
                    (*text).into(),
                    replace == value,
                    cx,
                )
                .on_change(move |_, _, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if let Some(answers) = this.answers.sections.get_mut(section) {
                            if value {
                                answers.replace.insert(path.clone());
                            } else {
                                answers.replace.remove(&path);
                            }
                        }
                        cx.notify();
                    });
                })
            })
            .collect::<Vec<_>>();
        row.child(
            RadioGroup::new(("install-questions-clash", index))
                .aria_label(name)
                .axis(Axis::Horizontal)
                .flex()
                .flex_none()
                .gap_1()
                .children(radios),
        )
        .into_any_element()
    }

    /// The names more than one plugin brings, each asked once.
    fn shared(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.questions.shared.is_empty() {
            return None;
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut option_index = 0usize;
        for (row, name) in self.questions.shared.iter().enumerate() {
            if row > 0 {
                rows.push(Separator::horizontal().into_any_element());
            }
            let label = visible_text(&name.name);
            let chosen = self.answers.shared.get(row).copied();
            let radios = name
                .options()
                .into_iter()
                .map(|answer| {
                    let view = cx.weak_entity();
                    let id = ("install-questions-shared-option", option_index);
                    option_index += 1;
                    radio(
                        id,
                        self.questions.option_label(name, answer).into(),
                        chosen == Some(answer),
                        cx,
                    )
                    .on_change(move |_, _, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if let Some(slot) = this.answers.shared.get_mut(row) {
                                *slot = answer;
                            }
                            cx.notify();
                        });
                    })
                })
                .collect::<Vec<_>>();
            rows.push(
                v_flex()
                    .child(name_line(
                        ("install-questions-shared-name", row),
                        label.clone(),
                    ))
                    .child(
                        div().px(px(14.)).pb(px(10.)).child(
                            RadioGroup::new(("install-questions-shared", row))
                                .aria_label(label)
                                .axis(Axis::Horizontal)
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .children(radios),
                        ),
                    )
                    .into_any_element(),
            );
        }
        Some(section_group(
            ElementId::from("install-questions-shared-names"),
            ElementId::from("install-questions-shared-names-heading"),
            3,
            shared_heading(&self.questions.shared),
            vec![
                bordered(rows, cx),
                muted("install-questions-shared-note", SHARED_NOTE, cx),
            ],
            cx,
        ))
    }

    /// The section of the install at `index` in a batch: its name as a heading (with Keep all
    /// mine and Replace all when it asks about several names), where it comes from, then its
    /// questions.
    fn plugin_section(
        &self,
        index: usize,
        section: &BatchSection,
        first: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let name = visible_text(&section.name);
        let bulk = (section.replaceable().count() > 1).then(|| {
            h_flex()
                .flex_none()
                .gap_1()
                .child(
                    app_button(("install-questions-keep-all", index), ButtonRole::Neutral)
                        .label(KEEP_ALL_MINE)
                        .accessibility_label(format!("{KEEP_ALL_MINE} for {name}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.answers.answer_all(&this.questions, index, false);
                            cx.notify();
                        })),
                )
                .child(
                    app_button(
                        ("install-questions-replace-all", index),
                        ButtonRole::Neutral,
                    )
                    .label(REPLACE_ALL)
                    .accessibility_label(format!("{REPLACE_ALL} for {name}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.answers.answer_all(&this.questions, index, true);
                        cx.notify();
                    })),
                )
        });
        let heading = h_flex()
            .justify_between()
            .items_center()
            .gap_3()
            .child(
                div()
                    .id(("install-questions-plugin-heading", index))
                    .test_support()
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(name.clone())
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(name),
            )
            .children(bulk);
        v_flex()
            .id(("install-questions-plugin", index))
            .test_support()
            .role(Role::Group)
            .gap(px(16.))
            .child(v_flex().gap_1().child(heading).child(muted(
                ("install-questions-subtitle", index),
                section.subtitle.clone(),
                cx,
            )))
            .children(self.tool_access(index, section, cx))
            .children(self.names(index, section, first, cx))
            .into_any_element()
    }

    /// The one line for the plugins that ask nothing, which opens to name them.
    fn quiet(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let quiet = self.questions.quiet();
        if quiet.is_empty() {
            return None;
        }
        let others_ask = quiet.len() < self.questions.sections.len();
        let open = self.quiet_open;
        Some(
            v_flex()
                .id("install-questions-quiet")
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .child(muted(
                            "install-questions-quiet-line",
                            quiet_line(quiet.len(), others_ask),
                            cx,
                        ))
                        .child(
                            app_button("install-questions-quiet-toggle", ButtonRole::Neutral)
                                .label(if open { SHOW_FEWER } else { SHOW_ALL })
                                .aria_expanded(open)
                                .flex_none()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.quiet_open = !this.quiet_open;
                                    cx.notify();
                                })),
                        ),
                )
                .when(open, |this| {
                    this.child(muted(
                        "install-questions-quiet-names",
                        quiet_names(&quiet),
                        cx,
                    ))
                })
                .into_any_element(),
        )
    }

    /// The sections of a batch: its line, the shared names, each plugin that asks, and the
    /// ones that ask nothing.
    fn batch(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut children = vec![muted(
            "install-questions-subtitle",
            self.questions.batch_subtitle(),
            cx,
        )];
        children.extend(self.shared(cx));
        let mut first = 0;
        for (index, section) in self.questions.sections.iter().enumerate() {
            if !section.asks() {
                continue;
            }
            children.push(Separator::horizontal().into_any_element());
            children.push(self.plugin_section(index, section, first, cx));
            first += section.questions.name_questions().count();
        }
        if let Some(quiet) = self.quiet(cx) {
            children.push(Separator::horizontal().into_any_element());
            children.push(quiet);
        }
        children
    }

    /// One source's questions, as its dialog always asked them.
    fn single(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(section) = self.questions.sections.first() else {
            return Vec::new();
        };
        let mut children = vec![muted(
            "install-questions-subtitle",
            section.subtitle.clone(),
            cx,
        )];
        children.extend(self.tool_access(0, section, cx));
        children.extend(self.names(0, section, 0, cx));
        children
    }
}

/// A section of the dialog: a group led by its heading at `level` (the heading names it, so the
/// group carries no name of its own), then `body`.
fn section_group(
    id: ElementId,
    heading_id: ElementId,
    level: usize,
    heading: String,
    body: Vec<AnyElement>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id(id)
        .test_support()
        .role(Role::Group)
        .gap(px(10.))
        .child(
            div()
                .id(heading_id)
                .test_support()
                .role(Role::Heading)
                .aria_level(level)
                .aria_label(heading.clone())
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
                .child(heading),
        )
        .children(body)
        .into_any_element()
}

/// Rows in one bordered box.
fn bordered(rows: Vec<AnyElement>, cx: &App) -> AnyElement {
    v_flex()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .children(rows)
        .into_any_element()
}

/// A row that starts with a name, for the answers after it.
fn name_line(id: impl Into<ElementId>, name: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id)
        .justify_between()
        .items_center()
        .gap_3()
        .px(px(14.))
        .py(px(10.))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(name.into()),
        )
}

/// One answer of a radio group, labelled `text`.
fn radio(
    id: impl Into<ElementId>,
    text: SharedString,
    selected: bool,
    cx: &App,
) -> gpui_base::Radio {
    choice(id, text.clone(), selected, false, cx)
        .h(px(28.))
        .px_3()
        .flex()
        .items_center()
        .text_sm()
        .child(text)
}

/// A muted line, named by its text.
fn muted(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> AnyElement {
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(text.clone())
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
}

impl Focusable for BatchInstallQuestionsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BatchInstallQuestionsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let children = if self.questions.single() {
            self.single(cx)
        } else {
            self.batch(cx)
        };
        v_flex()
            .id("install-questions")
            .track_focus(&self.focus)
            .gap(px(24.))
            .children(children)
    }
}

/// The dialog's footer, Cancel and Add, which stays in view while the questions scroll.
pub(crate) struct InstallQuestionsFooter {
    questions: Entity<BatchInstallQuestionsView>,
}

impl InstallQuestionsFooter {
    pub(crate) const fn new(questions: Entity<BatchInstallQuestionsView>) -> Self {
        Self { questions }
    }
}

impl Render for InstallQuestionsFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cancel = Rc::clone(&self.questions.read(cx).on_cancel);
        let questions = self.questions.clone();
        h_flex()
            .justify_end()
            .gap(px(8.))
            .child(
                app_button("install-questions-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(move |_, window, cx| cancel(window, cx)),
            )
            .child(
                app_button("install-questions-add", ButtonRole::Primary)
                    .label(SharedString::from(ADD))
                    .on_click(move |_, window, cx| {
                        let (answers, add) = {
                            let view = questions.read(cx);
                            (view.answers.clone(), Rc::clone(&view.on_add))
                        };
                        add(&answers, window, cx);
                    }),
            )
    }
}

/// The batch dialog opened before its plugins are read: the reading, then the questions in
/// place, in the same dialog. Its [`ReviewSheetFooter`] holds Cancel and Add.
pub(crate) struct ReviewSheet {
    title: SharedString,
    /// What the reading says: "Reading 7 of 19 plugins…".
    reading: SharedString,
    /// What Cancel runs while the plugins are read.
    on_cancel: CancelAction,
    /// The questions and their footer, once every plugin is read.
    asking: Option<(
        Entity<BatchInstallQuestionsView>,
        Entity<InstallQuestionsFooter>,
    )>,
    focus: FocusHandle,
}

impl ReviewSheet {
    pub(crate) fn new(
        title: String,
        reading: String,
        on_cancel: CancelAction,
        cx: &Context<Self>,
    ) -> Self {
        Self {
            title: title.into(),
            reading: reading.into(),
            on_cancel,
            asking: None,
            focus: cx.focus_handle(),
        }
    }

    pub(crate) fn title(&self) -> SharedString {
        self.title.clone()
    }

    /// The reading moved on.
    pub(crate) fn set_reading(&mut self, reading: String, cx: &mut Context<Self>) {
        let reading = SharedString::from(reading);
        if self.reading != reading {
            self.reading = reading;
            cx.notify();
        }
    }

    /// Every plugin was read: the dialog asks `questions`, titled `title`, in place.
    pub(crate) fn ask(
        &mut self,
        title: String,
        questions: Entity<BatchInstallQuestionsView>,
        cx: &mut Context<Self>,
    ) {
        self.title = title.into();
        let footer = cx.new(|_| InstallQuestionsFooter::new(questions.clone()));
        self.asking = Some((questions, footer));
        cx.notify();
    }

    /// The questions shown, once every plugin is read.
    pub(crate) fn questions(&self) -> Option<&Entity<BatchInstallQuestionsView>> {
        self.asking.as_ref().map(|(questions, _)| questions)
    }

    /// Return: adds with the answers shown, once the questions are; nothing while reading.
    pub(crate) fn add(sheet: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let Some(questions) = sheet.read(cx).questions().cloned() else {
            return;
        };
        let (answers, add) = {
            let view = questions.read(cx);
            (view.answers.clone(), Rc::clone(&view.on_add))
        };
        add(&answers, window, cx);
    }

    /// Escape or Cancel: stops the reading, or cancels the questions.
    pub(crate) fn cancel(sheet: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let sheet = sheet.read(cx);
        let cancel = sheet.questions().map_or_else(
            || Rc::clone(&sheet.on_cancel),
            |questions| Rc::clone(&questions.read(cx).on_cancel),
        );
        cancel(window, cx);
    }
}

impl Focusable for ReviewSheet {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.questions().map_or_else(
            || self.focus.clone(),
            |questions| questions.read(cx).focus_handle(cx),
        )
    }
}

impl Render for ReviewSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.questions() {
            Some(questions) => questions.clone().into_any_element(),
            None => v_flex()
                .id("review-sheet")
                .track_focus(&self.focus)
                .child(loading_panel(
                    "review-sheet-reading",
                    self.reading.clone(),
                    cx,
                ))
                .into_any_element(),
        }
    }
}

/// The footer of a [`ReviewSheet`]: while the plugins are read, Cancel stops it and Add is busy;
/// then the questions' own footer.
pub(crate) struct ReviewSheetFooter {
    sheet: Entity<ReviewSheet>,
    _sheet_changed: gpui::Subscription,
}

impl ReviewSheetFooter {
    pub(crate) fn new(sheet: Entity<ReviewSheet>, cx: &mut Context<Self>) -> Self {
        Self {
            _sheet_changed: cx.observe(&sheet, |_, _, cx| cx.notify()),
            sheet,
        }
    }
}

impl Render for ReviewSheetFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((_, footer)) = &self.sheet.read(cx).asking {
            return footer.clone().into_any_element();
        }
        let sheet = self.sheet.clone();
        h_flex()
            .justify_end()
            .gap(px(8.))
            .child(
                app_button("install-questions-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(move |_, window, cx| ReviewSheet::cancel(&sheet, window, cx)),
            )
            .child(
                app_button("install-questions-add", ButtonRole::Primary)
                    .label(SharedString::from(ADD))
                    .loading(true)
                    .disabled(true),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::library::install_questions_presenters::ToolAccess;
    use desktop_ui::rendered_node;
    use domain::harness::HarnessId;
    use domain::resource::ResourceKind;
    use domain::upstream::UpstreamPath;
    use engine::install_preview::{NotReplaceable, Permission};
    use engine::one_click::{AskedPermission, ClashOptions, InstallQuestions};
    use gpui::VisualTestContext;

    fn clash(name: &str, kind: ResourceKind, options: ClashOptions) -> MemberClash {
        MemberClash {
            upstream_path: UpstreamPath::parse(name).ok(),
            name: name.into(),
            kind,
            options,
        }
    }

    fn drawn(cx: &mut VisualTestContext, id: impl Into<ElementId>) -> bool {
        let id = id.into();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            gpui_base::test_support::find(window, &[], &id).is_some()
        })
    }

    fn click(cx: &mut VisualTestContext, id: impl Into<ElementId>) {
        let id = id.into();
        let bounds = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            rendered_node(window, id).bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    }

    fn section(name: &str, questions: InstallQuestions) -> BatchSection {
        BatchSection {
            name: name.into(),
            subtitle: "acme/skills · 2 items".to_owned(),
            access: ToolAccess::of(&questions, Vec::new()),
            questions,
        }
    }

    fn view(
        questions: BatchQuestions,
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<BatchInstallQuestionsView>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        cx.add_window_view(move |_, cx| {
            BatchInstallQuestionsView::new(questions, Rc::new(|_, _, _| {}), Rc::new(|_, _| {}), cx)
        })
    }

    /// A name that can be replaced offers Keep yours and Replace; one that cannot only says it
    /// keeps yours. Show all opens the whole list of tools, says it is open, and closes it
    /// again.
    #[gpui::test]
    fn keep_yours_only_offers_no_replace_and_show_all_lists_every_tool(
        cx: &mut gpui::TestAppContext,
    ) {
        let questions = InstallQuestions {
            permissions: ["Read", "Grep", "Glob", "Edit", "Write"]
                .into_iter()
                .map(|tool| AskedPermission {
                    permission: Permission {
                        field: "allowed-tools".into(),
                        value: tool.into(),
                        entries: vec![tool.into()],
                    },
                    members: 1,
                })
                .collect(),
            clashes: vec![
                clash("study", ResourceKind::Skill, ClashOptions::KeepOrReplace),
                clash(
                    "reviewer",
                    ResourceKind::Agent,
                    ClashOptions::KeepYoursOnly(NotReplaceable::EditedIn(HarnessId::Codex)),
                ),
            ],
            ..InstallQuestions::default()
        };
        let (_, cx) = view(
            BatchQuestions {
                sections: vec![section("skills", questions)],
                shared: Vec::new(),
            },
            cx,
        );
        assert!(drawn(cx, ("install-questions-clash-option", 0usize)));
        assert!(drawn(cx, ("install-questions-clash-option", 1usize)));
        assert!(
            !drawn(cx, ("install-questions-clash", 1usize)),
            "no choice for a name that can't be replaced"
        );
        assert!(!drawn(cx, ("install-questions-clash-option", 2usize)));
        assert!(!drawn(cx, ("install-questions-clash-option", 3usize)));
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, ("install-questions-keeping", 1usize)).label(),
                Some("Keeping yours: you edited it in Codex")
            );
            assert_eq!(
                rendered_node(window, "install-questions-tools").label(),
                Some("5 tools: Read, Grep, Glob and 2 more")
            );
            assert_eq!(
                rendered_node(window, "install-questions-show-all").expanded(),
                Some(false)
            );
        });
        assert!(!drawn(cx, "install-questions-all-tools"));
        click(cx, "install-questions-show-all");
        assert!(drawn(cx, "install-questions-all-tools"));
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, "install-questions-all-tools").label(),
                Some("Read, Grep, Glob, Edit and Write")
            );
            let toggle = rendered_node(window, "install-questions-show-all");
            assert_eq!(toggle.expanded(), Some(true));
            assert_eq!(toggle.label(), Some(SHOW_FEWER));
        });
        click(cx, "install-questions-show-all");
        assert!(!drawn(cx, "install-questions-all-tools"));
    }

    /// A batch has a section per plugin that asks, headed by its name, with Keep all mine and
    /// Replace all for a plugin asking about several names; the plugins that ask nothing are
    /// one line that opens to name them.
    #[gpui::test]
    fn a_batch_heads_each_plugin_and_collapses_the_quiet_ones(cx: &mut gpui::TestAppContext) {
        let taken = |names: &[&str]| InstallQuestions {
            clashes: names
                .iter()
                .map(|name| clash(name, ResourceKind::Skill, ClashOptions::KeepOrReplace))
                .collect(),
            ..InstallQuestions::default()
        };
        let (view, cx) = view(
            BatchQuestions {
                sections: vec![
                    section("review-kit", taken(&["review", "study"])),
                    section("plain", InstallQuestions::default()),
                    section("notes", taken(&["notes"])),
                    section("quiet", InstallQuestions::default()),
                ],
                shared: Vec::new(),
            },
            cx,
        );
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, "install-questions-subtitle").label(),
                Some("4 plugins · 2 have something to decide")
            );
            let heading = rendered_node(window, ("install-questions-plugin-heading", 0usize));
            assert_eq!(heading.label(), Some("review-kit"));
            let group = rendered_node(window, ("install-questions-plugin", 0usize));
            assert_eq!(group.role(), Some(gpui::Role::Group));
            assert_eq!(
                group.label(),
                None,
                "the heading names the plugin; the group around it says nothing twice"
            );
            assert_eq!(
                rendered_node(window, "install-questions-quiet-line").label(),
                Some("2 more plugins ask nothing")
            );
        });
        assert!(drawn(cx, ("install-questions-plugin", 2usize)));
        assert!(!drawn(cx, ("install-questions-plugin", 1usize)));
        assert!(
            !drawn(cx, ("install-questions-replace-all", 2usize)),
            "one name needs no Replace all"
        );
        // notes' row follows review-kit's two.
        assert!(drawn(cx, ("install-questions-clash-option", 5usize)));
        click(cx, ("install-questions-replace-all", 0usize));
        let replaced = view.read_with(cx, |view, _| view.answers().sections[0].replace.len());
        assert_eq!(replaced, 2);
        click(cx, ("install-questions-keep-all", 0usize));
        let replaced = view.read_with(cx, |view, _| view.answers().sections[0].replace.len());
        assert_eq!(replaced, 0);
        assert!(!drawn(cx, "install-questions-quiet-names"));
        click(cx, "install-questions-quiet-toggle");
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, "install-questions-quiet-names").label(),
                Some("plain and quiet")
            );
        });
    }
}
