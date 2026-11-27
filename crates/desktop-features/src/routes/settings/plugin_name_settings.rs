//! Settings → Harnesses, "Plugin name":
//! the name Claude Code shows before each Kitling skill (`kitling:review`). Save checks the name,
//! stores it and applies it at once: Kitling moves its skills into the renamed plugin. An empty
//! name or `kitling` returns to the default.

use crate::shell::shell_state::WindowWidth;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone as StatusTone, status_line};
use engine::plugin_name::PluginNameProblem;
use gpui::{
    Axis, Context, Entity, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Window, prelude::*, px,
};
use gpui_component::{
    Disableable as _, IconName, Sizable as _, WindowExt as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};

pub(crate) const PLUGIN_NAME: &str = "Plugin name";
pub(crate) const DEFAULT_PLUGIN_NAME: &str = "kitling";
pub(crate) const SAVE: &str = "Save";
pub(crate) const NOT_PLAIN: &str =
    "Use lowercase letters, numbers, and dashes, starting with a letter.";
pub(crate) const TAKEN: &str = "Another skill or plugin in Claude Code already uses that name.";

/// The row's description, with the name in use: "Claude Code shows it before each skill, as in
/// kitling:review."
pub(crate) fn plugin_name_description(name: &str) -> String {
    format!("Claude Code shows it before each skill, as in {name}:review.")
}

/// What a refused name says.
pub(crate) const fn problem_message(problem: PluginNameProblem) -> &'static str {
    match problem {
        PluginNameProblem::NotPlain => NOT_PLAIN,
        PluginNameProblem::Taken => TAKEN,
    }
}

/// The notice after a save: "Claude Code now shows moonpay:review."
pub(crate) fn renamed_message(name: &str) -> String {
    format!("Claude Code now shows {name}:review.")
}

/// The name a typed value stores: `None` (the default) for an empty value or `kitling`.
pub(crate) fn stored_name(typed: &str) -> Option<String> {
    let typed = typed.trim();
    (!typed.is_empty() && typed != DEFAULT_PLUGIN_NAME).then(|| typed.to_owned())
}

/// Why a typed name can't be stored, checked as it is typed: [`NOT_PLAIN`] for a name that is
/// not lowercase letters, numbers and dashes starting with a letter; `None` for a plain name or
/// the default. Whether another plugin has it needs Claude Code's files, so Save checks that.
pub(crate) fn plugin_name_problem(typed: &str) -> Option<&'static str> {
    stored_name(typed)
        .filter(|name| !engine::plugin_name::valid_plugin_name(name))
        .map(|_| NOT_PLAIN)
}

/// The plugin name in use by this process. Desktop unit tests never read the real user's file.
pub(crate) fn current_name() -> String {
    if cfg!(any(test, feature = "test-support")) {
        return DEFAULT_PLUGIN_NAME.to_owned();
    }
    runtime::preferences::load_plugin_name().unwrap_or_else(|| DEFAULT_PLUGIN_NAME.to_owned())
}

/// Checks and stores `name` (`None` for the default).
pub(crate) fn save_name(name: Option<&str>) -> Result<(), SharedString> {
    if cfg!(any(test, feature = "test-support")) {
        return Ok(());
    }
    if let Some(name) = name {
        runtime::preferences::check_plugin_name(name)
            .map_err(|problem| SharedString::from(problem_message(problem)))?;
    }
    runtime::preferences::save_plugin_name(name).map_err(|error| match error {
        runtime::preferences::PreferenceError::Write { source, .. } => {
            SharedString::from(source.to_string())
        }
        other => SharedString::from(other.to_string()),
    })
}

pub(crate) struct PluginNameSettingsView {
    /// The name in use.
    in_use: String,
    /// Built on first render, which has the window an input needs.
    input: Option<Entity<InputState>>,
    /// Why the last Save was refused.
    error: Option<SharedString>,
    changed: Option<gpui::Subscription>,
}

impl PluginNameSettingsView {
    pub(crate) fn new() -> Self {
        Self {
            in_use: current_name(),
            input: None,
            error: None,
            changed: None,
        }
    }

    fn input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.input {
            return input.clone();
        }
        let in_use = self.in_use.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(DEFAULT_PLUGIN_NAME)
                .default_value(in_use)
        });
        // Typing checks the name at once (a name that is not plain says why), and Return saves.
        self.changed =
            Some(
                cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                    InputEvent::Change => {
                        this.error = plugin_name_problem(&this.typed(cx)).map(SharedString::from);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    _ => {}
                }),
            );
        self.input = Some(input.clone());
        input
    }

    fn typed(&self, cx: &Context<Self>) -> String {
        self.input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default()
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.typed(cx);
        if let Some(problem) = plugin_name_problem(&typed) {
            self.error = Some(problem.into());
            cx.notify();
            return;
        }
        let name = stored_name(&typed);
        let shown = name
            .clone()
            .unwrap_or_else(|| DEFAULT_PLUGIN_NAME.to_owned());
        if shown == self.in_use {
            return;
        }
        match save_name(name.as_deref()) {
            Ok(()) => {
                crate::routes::setup::setup_view::apply_plugin_name(name, cx);
                window.push_notification(
                    gpui_component::notification::Notification::success(renamed_message(&shown)),
                    cx,
                );
                self.in_use = shown;
                self.error = None;
            }
            Err(message) => self.error = Some(message),
        }
        cx.notify();
    }
}

impl Render for PluginNameSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.input(window, cx);
        let typed = stored_name(&self.typed(cx)).unwrap_or_else(|| DEFAULT_PLUGIN_NAME.to_owned());
        let unchanged = typed == self.in_use || plugin_name_problem(&self.typed(cx)).is_some();
        let field = h_flex()
            .gap_2()
            .child(
                Input::new(&input)
                    .aria_label(PLUGIN_NAME)
                    .w(px(160.))
                    .small(),
            )
            .child(
                app_button("plugin-name-save", ButtonRole::Neutral)
                    .label(SAVE)
                    .disabled(unchanged)
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            );
        let status = self.error.clone().map(|message| {
            status_line(
                "plugin-name-error",
                message,
                StatusTone::Error,
                IconName::TriangleAlert,
                cx,
            )
        });
        v_flex()
            .gap_2()
            .child(super::settings_view::plugin_name_row(
                plugin_name_description(&self.in_use),
                field,
                // Beside the Settings sidebar a narrow window's panel cannot hold the
                // description, the field, and Save in one row.
                match WindowWidth::of(window.viewport_size().width) {
                    WindowWidth::Narrow => Axis::Vertical,
                    WindowWidth::Wide => Axis::Horizontal,
                },
            ))
            .children(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_name_or_kitling_stores_the_default() {
        assert_eq!(stored_name(""), None);
        assert_eq!(stored_name("  kitling "), None);
        assert_eq!(stored_name(" moonpay "), Some("moonpay".to_owned()));
    }

    #[test]
    fn copy_names_the_plugin_in_use() {
        assert_eq!(
            plugin_name_description("moonpay"),
            "Claude Code shows it before each skill, as in moonpay:review."
        );
        assert_eq!(
            renamed_message("moonpay"),
            "Claude Code now shows moonpay:review."
        );
        assert_eq!(problem_message(PluginNameProblem::Taken), TAKEN);
        assert_eq!(problem_message(PluginNameProblem::NotPlain), NOT_PLAIN);
    }
}
