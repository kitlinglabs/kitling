//! The one dialog adding opens when it has something to decide, for one source or a batch.
//!
//! Cancel installs nothing; Add installs with the answers. A batch the person just chose opens
//! this dialog before its plugins are read ([`ReviewSheet`]), then shows the questions in place.

use super::install_questions_presenters::{
    ADD, BatchAnswers, BatchQuestions, BatchSection, KEEP_ALL_MINE, NEW_NAME, NameChoice,
    REPLACE_ALL, SHARED_NOTE, SHOW_ALL, SHOW_FEWER, TOOL_ACCESS, both_line, cant_replace,
    name_options, names_heading, quiet_line, quiet_names, replace_note, shared_heading,
};
use crate::routes::discover::sources::add_from_git::CANCEL;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::sheet_footer::sheet_footer;
use desktop_ui::primitives::status::{muted_line, text_line};
use domain::trust::visible_text;
use engine::one_click::MemberClash;
use gpui::{
    AnyElement, App, Axis, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, Render,
    Role, SharedString, Window, div, prelude::*, px,
};
use gpui_base::{RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    separator::Separator,
    v_flex,
};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

pub(crate) type AddAction = Rc<dyn Fn(&BatchAnswers, &mut Window, &mut App)>;
pub(crate) type CancelAction = Rc<dyn Fn(&mut Window, &mut App)>;

pub(crate) struct BatchInstallQuestionsView {
    questions: BatchQuestions,
    answers: BatchAnswers,
    all_tools: BTreeSet<usize>,
    quiet_open: bool,
    /// The fields for names the person types, by section and row, made with the first frame.
    name_fields: BTreeMap<usize, Entity<InputState>>,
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
            name_fields: BTreeMap::new(),
            on_add,
            on_cancel,
            focus: cx.focus_handle(),
        }
    }

    pub(crate) const fn answers(&self) -> &BatchAnswers {
        &self.answers
    }

    fn id(&self, base: &'static str, section: usize) -> ElementId {
        if self.questions.single() {
            base.into()
        } else {
            (base, section).into()
        }
    }

    /// A sheet's headings start at level 2: a section is level 2 on its own, and level 3
    /// under its plugin's heading in a batch.
    const fn level(&self) -> usize {
        if self.questions.single() { 2 } else { 3 }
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
                    text_line(self.id("install-questions-tools", index), line)
                        .flex_1()
                        .min_w_0()
                        .text_sm(),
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
            muted_line(
                self.id("install-questions-all-tools", index),
                access.all_tools(),
                cx,
            )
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

    /// The names the person must type, as `(section, row, clash)`: rows are numbered through the
    /// whole dialog, as [`Self::name_row`] numbers them.
    fn unnamed(&self) -> Vec<(usize, usize, MemberClash)> {
        let mut row = 0;
        let mut unnamed = Vec::new();
        for (section, questions) in self.questions.sections.iter().enumerate() {
            for clash in questions.questions.name_questions() {
                if clash.both_as.is_none() {
                    unnamed.push((section, row, clash.clone()));
                }
                row += 1;
            }
        }
        unnamed
    }

    fn ensure_name_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (section, row, clash) in self.unnamed() {
            if self.name_fields.contains_key(&row) {
                continue;
            }
            let field = cx.new(|cx| InputState::new(window, cx));
            cx.subscribe(&field, move |this, field, event, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(answers) = this.answers.sections.get_mut(section)
                {
                    let typed = field.read(cx).value().to_string();
                    answers.typed.insert(clash.upstream_path.clone(), typed);
                    cx.notify();
                }
            })
            .detach();
            self.name_fields.insert(row, field);
        }
    }

    /// One taken name of the install at `section`, the `index`th of the dialog: the name, then
    /// its answers as a radio group named by it, and what the chosen one does.
    fn name_row(
        &self,
        section: usize,
        index: usize,
        clash: &MemberClash,
        cx: &Context<Self>,
    ) -> AnyElement {
        const OPTIONS: usize = 3;
        let name = visible_text(&clash.name);
        let chosen = self
            .answers
            .sections
            .get(section)
            .map_or_default(|answers| answers.name(clash));
        let radios = name_options(clash)
            .iter()
            .enumerate()
            .map(|(option, choice)| {
                let choice = *choice;
                let path = clash.upstream_path.clone();
                let view = cx.weak_entity();
                radio(
                    ("install-questions-clash-option", index * OPTIONS + option),
                    choice.label().into(),
                    chosen == choice,
                    cx,
                )
                .on_change(move |_, _, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if let Some(answers) = this.answers.sections.get_mut(section) {
                            answers.names.insert(path.clone(), choice);
                        }
                        cx.notify();
                    });
                })
            })
            .collect::<Vec<_>>();
        let row = name_line(("install-questions-name", index), name.clone()).child(
            RadioGroup::new(("install-questions-clash", index))
                .aria_label(name)
                .axis(Axis::Horizontal)
                .flex()
                .flex_none()
                .gap_1()
                .children(radios),
        );
        let both = chosen == NameChoice::KeepBoth;
        let field = self
            .name_fields
            .get(&index)
            .filter(|_| both && clash.both_as.is_none());
        let below = [
            both.then(|| both_line(clash))
                .flatten()
                .map(|line| muted(("install-questions-both", index), line, cx)),
            field.map(|field| {
                h_flex()
                    .items_center()
                    .gap_3()
                    .child(div().text_sm().child(NEW_NAME))
                    .child(
                        div()
                            .id(("install-questions-new-name", index))
                            .test_support()
                            .flex_1()
                            .child(Input::new(field).aria_label(NEW_NAME).small()),
                    )
                    .into_any_element()
            }),
            cant_replace(clash)
                .map(|line| muted(("install-questions-cant-replace", index), line, cx)),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        v_flex()
            .child(row)
            .when(!below.is_empty(), |this| {
                this.child(v_flex().px(px(14.)).pb(px(10.)).gap_1().children(below))
            })
            .into_any_element()
    }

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
            2,
            shared_heading(&self.questions.shared),
            vec![
                bordered(rows, cx),
                muted("install-questions-shared-note", SHARED_NOTE, cx),
            ],
            cx,
        ))
    }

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
        let title = h_flex()
            .justify_between()
            .items_center()
            .gap_3()
            .child(
                heading(("install-questions-plugin-heading", index), name, 2)
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground),
            )
            .children(bulk);
        v_flex()
            .id(("install-questions-plugin", index))
            .test_support()
            .role(Role::Group)
            .gap(px(16.))
            .child(v_flex().gap_1().child(title).child(muted(
                ("install-questions-subtitle", index),
                section.subtitle.clone(),
                cx,
            )))
            .children(self.tool_access(index, section, cx))
            .children(self.names(index, section, first, cx))
            .into_any_element()
    }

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

/// A sheet's section under its heading: level 2 on its own, 3 under a plugin's heading.
fn section_group(
    id: ElementId,
    heading_id: ElementId,
    level: usize,
    title: String,
    body: Vec<AnyElement>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id(id)
        .test_support()
        .role(Role::Group)
        .gap(px(10.))
        .child(
            heading(heading_id, title, level)
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground),
        )
        .children(body)
        .into_any_element()
}

fn bordered(rows: Vec<AnyElement>, cx: &App) -> AnyElement {
    v_flex()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .children(rows)
        .into_any_element()
}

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

fn muted(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> AnyElement {
    muted_line(id, text, cx).into_any_element()
}

impl Focusable for BatchInstallQuestionsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BatchInstallQuestionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_name_fields(window, cx);
        let children = if self.questions.single() {
            self.single(cx)
        } else {
            self.batch(cx)
        };
        v_flex()
            .id("install-questions")
            .role(Role::Group)
            .aria_label("Review items")
            .track_focus(&self.focus)
            .gap(px(24.))
            .children(children)
    }
}

pub(crate) struct InstallQuestionsFooter {
    questions: Entity<BatchInstallQuestionsView>,
    _answers_changed: gpui::Subscription,
}

impl InstallQuestionsFooter {
    pub(crate) fn new(
        questions: Entity<BatchInstallQuestionsView>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            _answers_changed: cx.observe(&questions, |_, _, cx| cx.notify()),
            questions,
        }
    }
}

impl Render for InstallQuestionsFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.questions.read(cx);
        let cancel = Rc::clone(&view.on_cancel);
        let waits = view.answers.waits_for_a_name(&view.questions);
        let questions = self.questions.clone();
        sheet_footer()
            .child(
                app_button("install-questions-cancel", ButtonRole::Neutral)
                    .label(CANCEL)
                    .on_click(move |_, window, cx| cancel(window, cx)),
            )
            .child(
                app_button("install-questions-add", ButtonRole::Primary)
                    .label(SharedString::from(ADD))
                    .disabled(waits)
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

pub(crate) struct ReviewSheet {
    title: SharedString,
    reading: SharedString,
    on_cancel: CancelAction,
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

    pub(crate) fn set_reading(&mut self, reading: String, cx: &mut Context<Self>) {
        let reading = SharedString::from(reading);
        if self.reading != reading {
            self.reading = reading;
            cx.notify();
        }
    }

    pub(crate) fn ask(
        &mut self,
        title: String,
        questions: Entity<BatchInstallQuestionsView>,
        cx: &mut Context<Self>,
    ) {
        self.title = title.into();
        let footer = cx.new(|cx| InstallQuestionsFooter::new(questions.clone(), cx));
        self.asking = Some((questions, footer));
        cx.notify();
    }

    pub(crate) fn questions(&self) -> Option<&Entity<BatchInstallQuestionsView>> {
        self.asking.as_ref().map(|(questions, _)| questions)
    }

    pub(crate) fn add(sheet: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let Some(questions) = sheet.read(cx).questions().cloned() else {
            return;
        };
        let (answers, add) = {
            let view = questions.read(cx);
            if view.answers.waits_for_a_name(&view.questions) {
                return;
            }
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
                .role(Role::Group)
                .aria_label("Review items")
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
        sheet_footer()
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
    use crate::routes::discover::install::install_questions_presenters::ToolAccess;
    use crate::test_harness::{click, drawn};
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
            both_as: domain::identifiers::ResourceSlug::try_new(format!("acme-{name}")).ok(),
        }
    }

    fn section(name: &str, questions: InstallQuestions) -> BatchSection {
        BatchSection {
            name: name.into(),
            subtitle: "acme/skills: 2 items".to_owned(),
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

    #[gpui::test]
    fn a_name_that_cant_be_replaced_says_why_and_show_all_lists_every_tool(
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
                    ClashOptions::CantReplace(NotReplaceable::EditedIn(HarnessId::Codex)),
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
        // Keep both, Keep yours and Replace for study; no Replace for reviewer.
        for (option, offered) in [(0_usize, true), (2, true), (3, true), (4, true), (5, false)] {
            assert_eq!(
                drawn(("install-questions-clash-option", option), cx),
                offered,
                "option {option}"
            );
        }
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, ("install-questions-both", 0usize)).label(),
                Some("Adds it as acme-study. Yours keeps its name."),
                "Keep both is chosen until the person says otherwise"
            );
            assert_eq!(
                rendered_node(window, ("install-questions-cant-replace", 1usize)).label(),
                Some("Can't replace yours: you edited it in Codex.")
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
        assert!(!drawn("install-questions-all-tools", cx));
        click("install-questions-show-all", cx);
        assert!(drawn("install-questions-all-tools", cx));
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, "install-questions-all-tools").label(),
                Some("Read, Grep, Glob, Edit and Write")
            );
            let toggle = rendered_node(window, "install-questions-show-all");
            assert_eq!(toggle.expanded(), Some(true));
            assert_eq!(toggle.label(), Some(SHOW_FEWER));
        });
        click("install-questions-show-all", cx);
        assert!(!drawn("install-questions-all-tools", cx));
    }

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
                Some("4 plugins, 2 have something to decide")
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
        assert!(drawn(("install-questions-plugin", 2usize), cx));
        assert!(!drawn(("install-questions-plugin", 1usize), cx));
        assert!(
            !drawn(("install-questions-replace-all", 2usize), cx),
            "one name needs no Replace all"
        );
        // notes' row follows review-kit's two.
        assert!(drawn(("install-questions-clash-option", 8usize), cx));
        click(("install-questions-replace-all", 0usize), cx);
        let answers = |cx: &VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.answers().sections[0]
                    .names
                    .values()
                    .copied()
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(answers(cx), [NameChoice::Replace; 2]);
        click(("install-questions-keep-all", 0usize), cx);
        assert_eq!(answers(cx), [NameChoice::KeepYours; 2]);
        assert!(!drawn("install-questions-quiet-names", cx));
        click("install-questions-quiet-toggle", cx);
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, "install-questions-quiet-names").label(),
                Some("plain and quiet")
            );
        });
    }

    #[gpui::test]
    fn a_name_whose_longer_one_is_taken_is_asked_for_and_add_waits(cx: &mut gpui::TestAppContext) {
        let mut review = clash("review", ResourceKind::Skill, ClashOptions::KeepOrReplace);
        review.both_as = None;
        let questions = BatchQuestions {
            sections: vec![section(
                "skills",
                InstallQuestions {
                    clashes: vec![review],
                    ..InstallQuestions::default()
                },
            )],
            shared: Vec::new(),
        };
        let (view, cx) = view(questions, cx);
        assert!(drawn(("install-questions-new-name", 0usize), cx));
        let waits = |cx: &VisualTestContext| {
            view.read_with(cx, |view, _| view.answers.waits_for_a_name(&view.questions))
        };
        assert!(waits(cx));
        let field = view.read_with(cx, |view, _| view.name_fields[&0].clone());
        field.update_in(cx, |field, window, cx| {
            field.set_value("Team review", window, cx);
            cx.emit(InputEvent::Change);
        });
        cx.run_until_parked();
        assert!(!waits(cx));

        click(("install-questions-clash-option", 1usize), cx);
        assert!(
            !drawn(("install-questions-new-name", 0usize), cx),
            "Keep yours adds nothing to name"
        );
    }
}
