//! Kitling's prefix: the name before each of the person's own skills in every harness
//! (`kitling-review`), and Kitling's plugin name in Claude Code (`/kitling:review`). Plugin items
//! keep their plugin's name.
//!
//! One field, in two places. Settings → Harnesses has the Prefix section, with the live result
//! above the field: Return in the field asks "Change prefix to <p>?"; Cancel changes nothing.
//! Setup's Harnesses step has one line, "Your skills will show as kitling-review.", whose Change
//! shows the field inline; what is chosen there is saved with the harness choice.

use crate::routes::library::library_session_controller::LibrarySessionController;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone as StatusTone, status_line};
use engine::plugin_name::{DEFAULT_PREFIX, PluginNameProblem, named};
use gpui::{
    Context, Entity, IntoElement, ParentElement as _, PromptButton, PromptLevel, Render,
    SharedString, Styled as _, Subscription, Window, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};

pub(crate) const PREFIX: &str = "Prefix";
pub(crate) const NOT_PLAIN: &str = "Use lowercase letters, numbers and dashes.";
pub(crate) const TAKEN: &str = "Another skill or plugin in Claude Code already uses that name.";
pub(crate) const CHANGE: &str = "Change";
const EXAMPLE: &str = "review";

/// The name a skill of the person's own named `review` shows as.
pub(crate) fn example(prefix: &str) -> String {
    named(prefix, EXAMPLE)
}

const SENTENCE_START: &str = "Your skills will show as";

/// Setup's line, `shown` being the [`example`]: "Your skills will show as kitling-review."
pub(crate) fn sentence(shown: &str) -> String {
    format!("{SENTENCE_START} {shown}.")
}

/// The [`example`] in the code face, as the person will type it.
fn example_code(shown: impl Into<SharedString>, cx: &gpui::App) -> gpui::Div {
    gpui::div()
        .font_family(cx.theme().mono_font_family.clone())
        .text_sm()
        .text_color(cx.theme().foreground)
        .child(shown.into())
}

pub(crate) fn problem_message(problem: PluginNameProblem, name: &str) -> SharedString {
    match problem {
        PluginNameProblem::NotPlain => NOT_PLAIN.into(),
        PluginNameProblem::Taken => TAKEN.into(),
        PluginNameProblem::Plugin => format!("{name} is a plugin. Try another.").into(),
    }
}

/// The "Change prefix to af?" sheet: title and detail. `items` is how many of the person's own
/// items it renames, when known.
pub(crate) fn change_prompt(from: &str, to: &str, items: Option<usize>) -> (String, String) {
    let items = match items {
        None | Some(0) => String::new(),
        Some(1) => "1 item. ".to_owned(),
        Some(count) => format!("{count} items. "),
    };
    (
        format!("Change prefix to {to}?"),
        format!(
            "{} → {}\n{items}Plugin items don't change.",
            example(from),
            example(to)
        ),
    )
}

/// The prefix typed, or `None` when what is typed is not one: why is [`typed_problem`].
fn typed_prefix(typed: &str) -> Option<&str> {
    let typed = typed.trim();
    engine::plugin_name::valid_plugin_name(typed).then_some(typed)
}

/// Why a typed prefix can't be used, checked as it is typed. Whether a plugin has it needs
/// Claude Code's files, so saving checks that.
pub(crate) fn typed_problem(typed: &str) -> Option<&'static str> {
    typed_prefix(typed).is_none().then_some(NOT_PLAIN)
}

/// The stored prefix (`None`: the default), as the plugin-name preference holds it.
fn stored_name(prefix: &str) -> Option<String> {
    (prefix != DEFAULT_PREFIX).then(|| prefix.to_owned())
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The prefix stored in a sandbox (tests, verify, kitling-bombadil), which never reads or
    /// writes the real user's preference files.
    static SANDBOX_PREFIX: std::cell::RefCell<String> =
        std::cell::RefCell::new(DEFAULT_PREFIX.to_owned());
}

/// The prefix chosen, which is also Kitling's plugin name in Claude Code.
pub(crate) fn current_prefix() -> String {
    #[cfg(any(test, feature = "test-support"))]
    {
        SANDBOX_PREFIX.with(|stored| stored.borrow().clone())
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        runtime::preferences::load_plugin_name().unwrap_or_else(|| DEFAULT_PREFIX.to_owned())
    }
}

/// Starts a sandbox as a new Library starts: the prefix `kitling`, stored and in use.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn start_sandbox_prefix(cx: &mut gpui::App) {
    SANDBOX_PREFIX.with(|stored| DEFAULT_PREFIX.clone_into(&mut stored.borrow_mut()));
    crate::routes::setup::setup_view::apply_prefix(None, cx);
}

/// Stores the prefix, then applies it: Kitling renames its own copies.
pub(crate) fn save_prefix(prefix: &str, cx: &mut gpui::App) -> Result<(), SharedString> {
    let name = stored_name(prefix);
    #[cfg(any(test, feature = "test-support"))]
    SANDBOX_PREFIX.with(|stored| prefix.clone_into(&mut stored.borrow_mut()));
    if !cfg!(any(test, feature = "test-support")) {
        if let Some(name) = name.as_deref() {
            runtime::preferences::check_plugin_name(name)
                .map_err(|problem| problem_message(problem, name))?;
        }
        runtime::preferences::save_plugin_name(name.as_deref()).map_err(|error| match error {
            runtime::preferences::PreferenceError::Write { source, .. } => {
                SharedString::from(source.to_string())
            }
            other => SharedString::from(other.to_string()),
        })?;
    }
    crate::routes::setup::setup_view::apply_prefix(name, cx);
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Placement {
    /// Settings → Harnesses: a change asks first, then applies at once.
    Settings,
    /// Setup's Harnesses step: a choice waits for Continue ([`PrefixView::commit`]).
    Setup,
}

pub(crate) struct PrefixView {
    placement: Placement,
    library: Option<Entity<LibrarySessionController>>,
    /// In use.
    prefix: String,
    /// Setup: Change was pressed.
    open: bool,
    input: Option<Entity<InputState>>,
    error: Option<SharedString>,
    changed: Option<Subscription>,
}

impl PrefixView {
    pub(crate) fn new(
        placement: Placement,
        library: Option<Entity<LibrarySessionController>>,
    ) -> Self {
        Self {
            placement,
            library,
            prefix: current_prefix(),
            open: false,
            input: None,
            error: None,
            changed: None,
        }
    }

    /// Reads the prefix again (Settings or another window may have changed it); the field
    /// shows it from the next frame.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        self.prefix = current_prefix();
        self.error = None;
        self.input = None;
        self.changed = None;
        cx.notify();
    }

    /// Shows the stored prefix again when it changed elsewhere (Setup saves it on Continue);
    /// what is being typed stays while it hasn't.
    pub(crate) fn sync(&mut self, cx: &mut Context<Self>) {
        if current_prefix() != self.prefix {
            self.reload(cx);
        }
    }

    /// The prefix in use.
    pub(crate) fn in_use(&self) -> &str {
        &self.prefix
    }

    fn input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.input {
            return input.clone();
        }
        let prefix = self.prefix.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(DEFAULT_PREFIX)
                .default_value(prefix)
        });
        // Typing checks the prefix at once; Return in Settings asks to change it.
        self.changed =
            Some(
                cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                    InputEvent::Change => {
                        this.error = typed_problem(&this.typed(cx)).map(SharedString::from);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } if this.placement == Placement::Settings => {
                        this.ask_to_change(window, cx);
                    }
                    _ => {}
                }),
            );
        self.input = Some(input.clone());
        input
    }

    fn typed(&self, cx: &gpui::App) -> String {
        self.input.as_ref().map_or_else(
            || self.prefix.clone(),
            |input| input.read(cx).value().to_string(),
        )
    }

    /// What the person's skills show as with the field as it is now: the prefix in use while
    /// what is typed is not one.
    fn shown(&self, cx: &gpui::App) -> String {
        let typed = self.typed(cx);
        example(typed_prefix(&typed).unwrap_or(&self.prefix))
    }

    fn items(&self, cx: &gpui::App) -> Option<usize> {
        self.library.as_ref().and_then(|library| {
            library
                .read(cx)
                .library_route()
                .read(cx)
                .model()
                .library_status_read_model
                .as_ref()
                .map(|status| status.own_item_count)
        })
    }

    fn ask_to_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.typed(cx);
        let Some(to) = typed_prefix(&typed).map(ToOwned::to_owned) else {
            self.error = typed_problem(&typed).map(SharedString::from);
            cx.notify();
            return;
        };
        if to == self.prefix {
            return;
        }
        let (title, detail) = change_prompt(&self.prefix, &to, self.items(cx));
        let prompt = window.prompt(
            PromptLevel::Info,
            &title,
            Some(&detail),
            &[PromptButton::cancel("Cancel"), PromptButton::ok(CHANGE)],
            cx,
        );
        cx.spawn(async move |view, cx| {
            let changed = matches!(prompt.await, Ok(1));
            let _ = view.update(cx, |this, cx| {
                if changed {
                    this.apply(to, cx);
                } else {
                    // Cancel changes nothing, the field included.
                    this.reload(cx);
                }
            });
        })
        .detach();
    }

    fn apply(&mut self, prefix: String, cx: &mut Context<Self>) {
        match save_prefix(&prefix, cx) {
            Ok(()) => {
                self.prefix = prefix;
                self.error = None;
            }
            Err(message) => self.error = Some(message),
        }
        cx.notify();
    }

    /// Setup's Continue: saves what was chosen. `Err` says why it can't be (shown under the
    /// field), and Setup stays on the step.
    pub(crate) fn commit(&mut self, cx: &mut Context<Self>) -> Result<(), SharedString> {
        let typed = self.typed(cx);
        let Some(prefix) = typed_prefix(&typed).map(ToOwned::to_owned) else {
            let message = SharedString::from(NOT_PLAIN);
            self.error = Some(message.clone());
            self.open = true;
            cx.notify();
            return Err(message);
        };
        if prefix == self.prefix {
            return Ok(());
        }
        self.apply(prefix, cx);
        self.error.clone().map_or(Ok(()), |message| {
            self.open = true;
            Err(message)
        })
    }

    fn field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let input = self.input(window, cx);
        gpui::div()
            .id("prefix-field")
            .test_support()
            .child(
                Input::new(&input)
                    .aria_label(PREFIX)
                    .w(px(180.))
                    .small()
                    .when(self.error.is_some(), |field| {
                        field.border_color(cx.theme().danger)
                    }),
            )
            .into_any_element()
    }

    fn error_line(&self, cx: &gpui::App) -> Option<impl IntoElement> {
        self.error.clone().map(|message| {
            status_line(
                "prefix-error",
                message,
                StatusTone::Error,
                IconName::TriangleAlert,
                cx,
            )
        })
    }
}

impl Render for PrefixView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown(cx);
        match self.placement {
            Placement::Settings => {
                let field = self.field(window, cx);
                v_flex()
                    .gap_2()
                    .child(
                        // The section above is titled Prefix: the row shows only the example.
                        desktop_ui::primitives::setting_row::SettingRow::new("prefix-row", PREFIX)
                            .title_hidden(true)
                            .description(example_code(shown.clone(), cx))
                            .accessibility_description(shown)
                            .field(field),
                    )
                    .children(self.error_line(cx))
                    .into_any_element()
            }
            Placement::Setup => {
                let sentence = sentence(&shown);
                let field = self.open.then(|| self.field(window, cx));
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                // The sentence, with the example in the code face.
                                gpui::div()
                                    .id("setup-prefix-line")
                                    .test_support()
                                    .role(gpui::Role::Label)
                                    .aria_label(sentence)
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        h_flex()
                                            .child(SENTENCE_START)
                                            .child(example_code(shown, cx).ml_1())
                                            .child("."),
                                    ),
                            )
                            .when(!self.open, |this| {
                                this.child(
                                    app_button("setup-prefix-change", ButtonRole::Neutral)
                                        .link()
                                        .label(CHANGE)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open = true;
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .children(field)
                    .children(self.error_line(cx))
                    .into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_names_the_skill_as_each_harness_shows_it() {
        let sentence = |prefix| sentence(&example(prefix));
        assert_eq!(
            sentence("kitling"),
            "Your skills will show as kitling-review."
        );
        assert_eq!(sentence("af"), "Your skills will show as af-review.");
        assert_eq!(
            change_prompt("kitling", "af", Some(228)),
            (
                "Change prefix to af?".to_owned(),
                "kitling-review → af-review\n228 items. Plugin items don't change.".to_owned()
            )
        );
        assert_eq!(
            problem_message(PluginNameProblem::Plugin, "cloudflare"),
            "cloudflare is a plugin. Try another."
        );
        assert_eq!(
            problem_message(PluginNameProblem::NotPlain, "Acme"),
            NOT_PLAIN
        );
        assert_eq!(typed_problem("My Skills"), Some(NOT_PLAIN));
        assert_eq!(typed_problem(" af "), None);
    }

    fn mount(
        placement: Placement,
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<PrefixView>, &mut gpui::VisualTestContext) {
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|_, _| PrefixView::new(placement, None));
        crate::test_harness::settle(cx);
        (view, cx)
    }

    #[gpui::test]
    fn the_settings_row_leaves_its_name_to_the_section_heading(cx: &mut gpui::TestAppContext) {
        let (_, cx) = mount(Placement::Settings, cx);
        let painted = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            gpui_base::test_support::texts(window)
                .into_iter()
                .map(|text| text.text().to_owned())
                .collect::<Vec<_>>()
        });
        assert!(
            !painted.iter().any(|text| text == PREFIX),
            "the section above is titled Prefix: {painted:?}"
        );
        let row = cx.update(|window, _| desktop_ui::rendered_node(window, "prefix-row"));
        assert_eq!(row.label(), Some(PREFIX));
        assert_eq!(row.description(), Some("kitling-review"));
    }

    fn label(id: &'static str, cx: &mut gpui::VisualTestContext) -> Option<String> {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            gpui_base::test_support::find(window, &[], &id.into())
                .and_then(|node| node.label().map(ToOwned::to_owned))
        })
    }

    fn shown(id: &'static str, cx: &mut gpui::VisualTestContext) -> bool {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            gpui_base::test_support::find(window, &[], &id.into()).is_some()
        })
    }

    fn click(id: &'static str, cx: &mut gpui::VisualTestContext) {
        let bounds = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, id).bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        crate::test_harness::settle(cx);
    }

    fn type_prefix(view: &Entity<PrefixView>, text: &str, cx: &mut gpui::VisualTestContext) {
        cx.update(|window, cx| {
            let input = view.read(cx).input.clone();
            if let Some(input) = input {
                input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.focus(window, cx);
                });
            }
        });
        cx.simulate_input(text);
        crate::test_harness::settle(cx);
    }

    #[gpui::test]
    fn setup_shows_one_line_and_change_reveals_the_field(cx: &mut gpui::TestAppContext) {
        let (view, cx) = mount(Placement::Setup, cx);
        assert_eq!(
            label("setup-prefix-line", cx).as_deref(),
            Some("Your skills will show as kitling-review.")
        );
        assert!(!shown("prefix-field", cx), "the field waits for Change");

        click("setup-prefix-change", cx);

        assert!(shown("prefix-field", cx));
        assert!(!shown("setup-prefix-change", cx));
        type_prefix(&view, "af", cx);
        assert_eq!(
            label("setup-prefix-line", cx).as_deref(),
            Some("Your skills will show as af-review."),
            "the sentence follows the typing"
        );
        type_prefix(&view, "My Skills", cx);
        assert_eq!(label("prefix-error", cx).as_deref(), Some(NOT_PLAIN));
        assert_eq!(
            view.update(cx, PrefixView::commit),
            Err(SharedString::from(NOT_PLAIN)),
            "Continue waits for a prefix it can use"
        );
        type_prefix(&view, "af", cx);
        assert_eq!(
            view.read_with(cx, |view, _| view.in_use().to_owned()),
            "kitling",
            "nothing is saved before Continue"
        );
        assert!(view.update(cx, PrefixView::commit).is_ok());
        assert_eq!(view.read_with(cx, |view, _| view.in_use().to_owned()), "af");
        assert_eq!(current_prefix(), "af");
    }

    #[gpui::test]
    fn settings_shows_the_prefix_setup_changed(cx: &mut gpui::TestAppContext) {
        let (view, cx) = mount(Placement::Settings, cx);
        assert_eq!(
            view.read_with(cx, |view, _| view.in_use().to_owned()),
            "kitling"
        );
        // Setup's Continue saves the prefix chosen on its Harnesses step.
        cx.update(|_, cx| save_prefix("af", cx))
            .unwrap_or_else(|error| panic!("{error}"));
        view.update(cx, PrefixView::sync);
        crate::test_harness::settle(cx);
        assert_eq!(view.read_with(cx, |view, _| view.in_use().to_owned()), "af");
        assert_eq!(view.read_with(cx, PrefixView::typed), "af");
    }

    #[gpui::test]
    fn settings_asks_before_changing_and_cancel_changes_nothing(cx: &mut gpui::TestAppContext) {
        let (view, cx) = mount(Placement::Settings, cx);
        assert_eq!(label("prefix-row", cx).as_deref(), Some(PREFIX));
        let in_use = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| view.in_use().to_owned())
        };

        type_prefix(&view, "af", cx);
        cx.simulate_keystrokes("enter");
        crate::test_harness::settle(cx);
        assert_eq!(
            cx.pending_prompt(),
            Some(change_prompt("kitling", "af", None))
        );
        cx.simulate_prompt_answer("Cancel");
        crate::test_harness::settle(cx);
        assert_eq!(in_use(cx), "kitling");
        assert_eq!(
            view.read_with(cx, PrefixView::typed),
            "kitling",
            "the field shows the prefix in use again"
        );

        type_prefix(&view, "af", cx);
        cx.simulate_keystrokes("enter");
        crate::test_harness::settle(cx);
        cx.simulate_prompt_answer(CHANGE);
        crate::test_harness::settle(cx);
        assert_eq!(in_use(cx), "af");
        assert_eq!(current_prefix(), "af");
    }
}
