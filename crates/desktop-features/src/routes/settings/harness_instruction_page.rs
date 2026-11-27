//! The harness instruction page the Settings view shows in place of the Harnesses list: the
//! inline instruction editor, a picker when a harness has several instruction files, and the
//! load error with a retry. Its choices go to the Resource editor, which settles an open editor
//! before opening or leaving an instruction.

use super::{SettingsView, settings_page};
use crate::routes::library::library_projection::{
    GlobalInstructionSummary, global_instruction_summaries_from_read_model,
};
use crate::routes::paged_query_collection::{LOAD_FAILED_DESCRIPTION, TRY_AGAIN};
use crate::routes::resource_editor::instruction_history_button;
use crate::routes::resource_editor::state::InstructionEditorContext;
use crate::routes::usage::usage_presenters::join_names;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, toolbar_button};
use desktop_ui::primitives::error_state::ErrorState;
use domain::harness::HarnessId;
use gpui::{Context, Div, IntoElement, Stateful, div, prelude::*};
use gpui_component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};

const HARNESS_INSTRUCTION_PAGE_MAX_WIDTH: f32 = 960.;

/// The page's description: the file, where it applies, and the other harnesses that read it,
/// so saving from one harness's page never changes another's unannounced.
fn instruction_page_description(context: Option<&InstructionEditorContext>) -> String {
    let mut description = context
        .and_then(|context| context.file_name.as_deref())
        .map_or_else(String::new, |file_name| format!("{file_name} · "));
    description.push_str("Applies across projects.");
    if let Some(context) = context.filter(|context| !context.shared_with.is_empty()) {
        let others = context
            .shared_with
            .iter()
            .copied()
            .map(runtime::harness_catalog::display_name)
            .collect::<Vec<_>>();
        description.push_str(" Also used by ");
        description.push_str(&join_names(&others));
        description.push('.');
    }
    description
}

/// The page's error state when the instructions' read failed.
const INSTRUCTIONS_LOAD_FAILED: &str = "Couldn’t load these instructions";

impl SettingsView {
    fn render_harness_instruction_back_button(cx: &Context<Self>) -> impl IntoElement {
        h_flex().flex_shrink_0().child(
            toolbar_button("back-to-harnesses", cx)
                .icon(gpui_component::IconName::ChevronLeft)
                .label("Harnesses")
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(editor) = &this.resource_editor {
                        editor.update(cx, |editor, cx| {
                            editor.leave_harness_instruction(window, cx);
                        });
                    }
                })),
        )
    }

    /// Choosing between several instruction files for one harness.
    fn render_harness_instruction_picker(
        harness: HarnessId,
        entries: &[GlobalInstructionSummary],
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_2()
            .child(div().text_sm().font_medium().child("Instructions"))
            .children(entries.iter().enumerate().map(|(index, entry)| {
                let resource_id = entry.id.clone();
                toolbar_button(
                    (
                        gpui::ElementId::from("select-harness-instruction"),
                        resource_id.as_str().to_owned(),
                    ),
                    cx,
                )
                .label(format!("Instructions {}", index + 1))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let resource_id = resource_id.clone();
                    if let Some(editor) = &this.resource_editor {
                        editor.update(cx, |editor, cx| {
                            editor.open_harness_instruction(harness, resource_id, window, cx);
                        });
                    }
                }))
            }))
    }

    /// The instructions' read failed: what failed and a retry. The read's own error is logged
    /// where it arrives.
    fn render_harness_instruction_error(cx: &Context<Self>) -> impl IntoElement {
        ErrorState::new(
            "harness-instructions-error",
            INSTRUCTIONS_LOAD_FAILED,
            LOAD_FAILED_DESCRIPTION,
        )
        .action(
            app_button("retry-harness-instructions", ButtonRole::Neutral)
                .label(TRY_AGAIN)
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(editor) = &this.resource_editor {
                        editor.update(cx, |editor, cx| {
                            editor.retry_harness_instruction(window, cx);
                        });
                    }
                })),
        )
    }

    pub(super) fn render_harness_instruction_page(
        &self,
        harness: HarnessId,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let instruction_editor = self.instruction_editor.clone().filter(|_| {
            self.editor
                .as_ref()
                .is_some_and(|editor| editor.read(cx).intent().is_some())
        });
        let editor_open = instruction_editor.is_some();
        let detail_error = self.resource_route.read(cx).inspector().error().is_some();
        let instruction_entries = global_instruction_summaries_from_read_model(
            self.library_route
                .read(cx)
                .model()
                .library_status_read_model
                .as_deref(),
            Some(harness),
        );
        let loading = !editor_open && !detail_error;
        let body = v_flex()
            .id("harness-instruction-page")
            .w_full()
            .flex_1()
            .min_h_0()
            .gap_4()
            // The editor body is a view observing the editor state, so an edit redraws it alone.
            .children(instruction_editor)
            .when(instruction_entries.len() > 1, |this| {
                this.child(Self::render_harness_instruction_picker(
                    harness,
                    &instruction_entries,
                    cx,
                ))
            })
            .when(detail_error, |this| {
                this.child(Self::render_harness_instruction_error(cx))
            })
            .when(loading, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Loading instructions"),
                )
            });
        settings_page(
            format!(
                "Instructions for {}",
                runtime::harness_catalog::display_name(harness)
            ),
            Some(
                instruction_page_description(
                    self.editor
                        .as_ref()
                        .and_then(|editor| editor.read(cx).instruction_context.as_ref()),
                )
                .into(),
            ),
            HARNESS_INSTRUCTION_PAGE_MAX_WIDTH,
            Some(Self::render_harness_instruction_back_button(cx).into_any_element()),
            self.resource_editor
                .as_ref()
                .and_then(|editor| instruction_history_button(editor, cx)),
            body,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shared instructions name the file and every other harness that reads them; a new one,
    /// with no file yet, says only where it applies.
    #[test]
    fn the_description_names_the_file_and_the_other_harnesses() {
        let shared = InstructionEditorContext {
            harness: HarnessId::Codex,
            shared_with: vec![HarnessId::Cursor, HarnessId::OpenCode, HarnessId::Pi],
            file_name: Some("AGENTS.md".into()),
        };
        assert_eq!(
            instruction_page_description(Some(&shared)),
            "AGENTS.md · Applies across projects. Also used by Cursor, OpenCode and Pi."
        );
        let new = InstructionEditorContext {
            harness: HarnessId::Codex,
            shared_with: Vec::new(),
            file_name: None,
        };
        assert_eq!(
            instruction_page_description(Some(&new)),
            "Applies across projects."
        );
        assert_eq!(
            instruction_page_description(None),
            "Applies across projects."
        );
    }
}
