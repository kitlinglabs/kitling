//! Context changes requested from the Contexts route: naming, describing, deleting, files,
//! importing a folder, copying, and submitting.

use super::{ContextView, Copied, load_words};
use crate::features::collection_route::StackedPane;
use crate::presenters::{counted, user_operation_error};
use desktop_app::workspace_selection::WorkspaceSelection;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use domain::content_proposal::ContextSave;
use engine::context_import::{FolderImport, LARGE_IMPORT_TOKENS};
use engine::contexts::{ContextMutation, ContextMutationOutcome};
use gpui::{
    Context, Entity, Focusable as _, PathPromptOptions, Render, Role, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, StyledExt as _,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use std::path::{Path, PathBuf};

struct ContextTextDialog {
    title: &'static str,
    field_label: &'static str,
    placeholder: &'static str,
    required: bool,
    attempted: bool,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl ContextTextDialog {
    fn new(
        title: &'static str,
        field_label: &'static str,
        placeholder: &'static str,
        initial: &str,
        required: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(initial)
                .placeholder(placeholder)
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.attempted = false;
                window.refresh();
                cx.notify();
            }
        });
        Self {
            title,
            field_label,
            placeholder,
            required,
            attempted: false,
            input,
            _subscription: subscription,
        }
    }

    fn trimmed(&self, cx: &gpui::App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    fn is_missing_required(&self, cx: &gpui::App) -> bool {
        self.required && self.trimmed(cx).is_empty()
    }

    /// Cancel, and Save once a required name is typed.
    fn footer(dialog: &Entity<Self>, cx: &gpui::App) -> gpui::AnyElement {
        let save_disabled = dialog.read(cx).is_missing_required(cx);
        div()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                app_button("cancel-context-text", ButtonRole::Neutral)
                    .label("Cancel")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
                    }),
            )
            .child(
                app_button("save-context-text", ButtonRole::Primary)
                    .label("Save")
                    .disabled(save_disabled)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(
                            Box::new(gpui_component::dialog::Confirm { secondary: false }),
                            cx,
                        );
                    }),
            )
            .into_any_element()
    }
}

impl Render for ContextTextDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let invalid = self.attempted && self.is_missing_required(cx);
        v_flex()
            .id("context-text-dialog")
            .key_context(super::CONTEXT_NAME_DIALOG)
            .on_action(|_: &crate::actions::SaveResource, window, cx| {
                window.dispatch_action(
                    Box::new(gpui_component::dialog::Confirm { secondary: false }),
                    cx,
                );
            })
            .role(Role::Group)
            .aria_label(self.title)
            .on_action(|_: &gpui_component::input::Escape, window, cx| {
                window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
            })
            .gap_1p5()
            // Room for the field's focus ring, which the dialog body would clip.
            .py_1()
            .child(
                div()
                    .text_xs()
                    .font_medium()
                    .text_color(cx.theme().foreground)
                    .child(self.field_label),
            )
            .child(Input::new(&self.input).aria_label(self.placeholder))
            .when(invalid, |this| {
                this.child(
                    div()
                        .id("context-text-error")
                        .role(Role::Alert)
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child("Enter a name."),
                )
            })
    }
}

impl ContextView {
    pub(super) fn open_name_dialog(
        &mut self,
        title: &'static str,
        initial: &str,
        window: &Window,
        cx: &mut Context<Self>,
        mutation: impl Fn(String) -> ContextMutation + 'static,
    ) {
        self.open_text_dialog(
            title,
            "Name",
            "Name (required)",
            initial,
            true,
            window,
            cx,
            mutation,
        );
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one dialog builder shared by names and descriptions"
    )]
    pub(super) fn open_text_dialog(
        &mut self,
        title: &'static str,
        field_label: &'static str,
        placeholder: &'static str,
        initial: &str,
        required: bool,
        window: &Window,
        cx: &mut Context<Self>,
        mutation: impl Fn(String) -> ContextMutation + 'static,
    ) {
        if self.block_navigation_for_pending_edits(cx) {
            return;
        }
        let view = cx.entity();
        let mutation = std::rc::Rc::new(mutation);
        // The dialog outlives a Library switch; its Save acts only on the Library it opened in.
        let library = self.authoring.library();
        let initial = initial.to_owned();
        let spec = crate::shell::native_sheet::NativeSheetSpec::without_body(
            move |_| title.into(),
            gpui::size(px(440.), px(230.)),
        )
        .id("context-text-sheet")
        .scrollable_body(true);
        // The field is made in the sheet's own window, so it has the caret there.
        if let Err(error) = crate::shell::native_sheet::open_native_sheet_with(
            window,
            cx,
            spec,
            move |spec, sheet_window, cx| {
                let body = cx.new(|cx| {
                    ContextTextDialog::new(
                        title,
                        field_label,
                        placeholder,
                        &initial,
                        required,
                        sheet_window,
                        cx,
                    )
                });
                let focused_input = body.read(cx).input.clone();
                let footer_body = body.clone();
                let body_for_ok = body.clone();
                let spec = spec
                    .body_view(body)
                    .footer(move |_, cx| ContextTextDialog::footer(&footer_body, cx))
                    .on_ok(move |window, cx| {
                        let text = body_for_ok.read(cx).trimmed(cx);
                        if required && text.is_empty() {
                            let input = body_for_ok.update(cx, |this, cx| {
                                this.attempted = true;
                                cx.notify();
                                this.input.clone()
                            });
                            input.update(cx, |input, cx| input.focus(window, cx));
                            return false;
                        }
                        if !view.read(cx).authoring.is_library(library) {
                            // Kept open, so the typed text can still be copied before Cancel.
                            crate::shell::native_sheet::push_host_notification(
                                window,
                                gpui_component::notification::Notification::error(
                                    "You switched to another Library. Nothing was saved.",
                                ),
                                cx,
                            );
                            return false;
                        }
                        crate::shell::native_sheet::with_host_window(
                            window,
                            cx,
                            |host_window, cx| {
                                view.update(cx, |this, cx| {
                                    this.submit_mutation(mutation(text), host_window, cx)
                                })
                            },
                        )
                        .unwrap_or(false)
                    })
                    .initial_focus(move |_, cx| Some(focused_input.read(cx).focus_handle(cx)));
                (spec, ())
            },
        ) {
            tracing::warn!(%error, "failed to open the context text sheet");
        }
    }

    pub(super) fn delete_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.authoring.baseline().cloned() else {
            return;
        };
        self.confirm_delete(
            ContextMutation::DeleteDocument {
                id: document.id.to_string(),
                expected: engine::content::ContentPrecondition::from_document(&document),
            },
            &format!("Delete “{}”?", document.name),
            "This note will be permanently deleted.",
            window,
            cx,
        );
    }

    pub(super) fn delete_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(collection) = self.detail.clone() else {
            return;
        };
        self.confirm_delete(
            ContextMutation::DeleteCollection {
                id: collection.id.to_string(),
                expected_updated_at: collection.updated_at.clone(),
            },
            &format!("Delete “{}”?", collection.title),
            "This context and its notes will be permanently deleted. Its files stay where they are.",
            window,
            cx,
        );
    }

    fn confirm_delete(
        &mut self,
        mutation: ContextMutation,
        title: &str,
        detail: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.block_navigation_for_pending_edits(cx) {
            return;
        }
        let confirmation = window.prompt(
            gpui::PromptLevel::Critical,
            title,
            Some(detail),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok("Delete"),
            ],
            cx,
        );
        let request = self.authoring.begin_mutation();
        cx.spawn_in(window, async move |view, cx| {
            if matches!(confirmation.await, Ok(1)) {
                let _ = view.update_in(cx, |this, window, cx| {
                    if this.authoring.accepts_mutation(request) {
                        this.submit_mutation(mutation, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn submit_mutation(
        &mut self,
        mutation: ContextMutation,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mutating || self.authoring.is_saving() {
            return false;
        }
        // While the Library re-opens nothing can be sent; say so rather than drop the change.
        let Some(handle) = self.collections.request_handle().cloned() else {
            self.error = Some(crate::presenters::LIBRARY_REOPENING.into());
            cx.notify();
            return false;
        };
        let deleted_collection = match &mutation {
            ContextMutation::DeleteCollection { id, .. } => Some(id.clone()),
            _ => None,
        };
        let creates_document = matches!(mutation, ContextMutation::CreateDocumentFromName { .. });
        let creates_collection = matches!(
            &mutation,
            ContextMutation::CreateCollection { .. }
                | ContextMutation::Save {
                    save: ContextSave { context: None, .. },
                    ..
                }
        );
        let Some(receiver) = handle.mutate_context(mutation) else {
            self.error = Some(crate::presenters::LIBRARY_BUSY.into());
            cx.notify();
            return false;
        };
        let request = self.authoring.begin_mutation();
        self.mutating = true;
        self.error = None;
        self.mutation_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|error| crate::presenters::supervisor_error_message(&error));
            let _ = view.update_in(cx, |this, window, cx| {
                if !this.authoring.accepts_mutation(request) {
                    return;
                }
                this.mutating = false;
                match result {
                    Ok(ContextMutationOutcome::Collection(collection)) => {
                        let id = collection.id.to_string();
                        if this.selected_collection_id.as_deref() != Some(id.as_str()) {
                            // The file panel can be answered after another Context was opened,
                            // whose note may have unsaved edits.
                            if !creates_collection {
                                this.refresh(cx);
                                cx.notify();
                                return;
                            }
                            this.close_collection();
                            this.selected_collection_id = Some(id);
                            // A new or imported Context opens where the person can see it.
                            this.stacked_pane = StackedPane::Detail;
                        }
                        this.set_detail(Some(std::sync::Arc::new(collection)));
                        this.detail_title_focus.focus(window, cx);
                        this.refresh_open_collection(cx);
                    }
                    Ok(ContextMutationOutcome::Document(document)) => {
                        this.selected_document_id = Some(document.id.to_string());
                        this.document_body.update(cx, |state, cx| {
                            state.set_value(document.body.clone(), window, cx);
                        });
                        this.authoring.open(document);
                        if creates_document {
                            // A new note is empty; the person's next keystrokes write it.
                            this.document_body
                                .update(cx, |state, cx| state.focus(window, cx));
                        }
                        this.refresh_open_collection(cx);
                    }
                    Ok(ContextMutationOutcome::Deleted) => {
                        if let Some(id) = deleted_collection {
                            this.forget_deleted_collection(id);
                        } else {
                            this.selected_document_id = None;
                            this.authoring.close();
                        }
                        this.refresh_open_collection(cx);
                        this.open_first_collection_if_none(window, cx);
                    }
                    Ok(_) => {
                        this.error = Some(
                            "This item changed elsewhere. Reload it before trying again.".into(),
                        );
                        this.refresh_open_collection(cx);
                    }
                    Err(error) => {
                        this.error = Some(format!("Couldn’t update the context: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
        true
    }

    pub(super) fn add_files(&self, window: &Window, cx: &Context<Self>) {
        let (Some(collection), Some(root)) = (self.detail.clone(), self.project_root()) else {
            return;
        };
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add files".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let paths = match chosen_paths(selection.await) {
                Ok(Some(paths)) => paths,
                Ok(None) => return,
                Err(error) => {
                    let _ = view.update(cx, |this, cx| {
                        this.error = Some(user_operation_error("choose files", &error).into());
                        cx.notify();
                    });
                    return;
                }
            };
            let (inside, outside) = split_inside(&root, &paths);
            let _ = view.update_in(cx, |this, window, cx| {
                let current = collection
                    .files
                    .iter()
                    .map(|file| file.path.as_str())
                    .collect::<std::collections::HashSet<_>>();
                let files = inside
                    .into_iter()
                    .filter(|path| !current.contains(path.as_str()))
                    .collect::<Vec<_>>();
                // A change that can't be sent says why itself.
                let refused = !files.is_empty()
                    && !this.submit_mutation(
                        ContextMutation::Save {
                            save: ContextSave {
                                context: Some(collection.id.to_string()),
                                files,
                                ..ContextSave::default()
                            },
                            expected_updated_at: None,
                        },
                        window,
                        cx,
                    );
                // Said after the change is sent: sending clears the last message.
                if !refused && !outside.is_empty() {
                    this.error = Some(
                        format!(
                            "Only files in the project folder can be added; {} {} left out.",
                            outside.len(),
                            if outside.len() == 1 { "was" } else { "were" }
                        )
                        .into(),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn remove_file(&mut self, id: String, window: &Window, cx: &mut Context<Self>) {
        self.submit_mutation(ContextMutation::RemoveFile { id }, window, cx);
    }

    pub(super) fn mark_file_current(
        &mut self,
        id: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_mutation(ContextMutation::MarkFileCurrent { id }, window, cx);
    }

    pub(super) fn reveal_file(&self, path: &str, cx: &Context<Self>) {
        if let Some(root) = self.project_root() {
            cx.reveal_path(&root.join(path));
        }
    }

    pub(super) fn copy_context(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_collection_id.clone() else {
            return;
        };
        let Some(handle) = self.collections.request_handle().cloned() else {
            self.error = Some(crate::presenters::LIBRARY_REOPENING.into());
            cx.notify();
            return;
        };
        // Files may have changed since the last render, so render again and copy that.
        self.pending_copy = true;
        self.copy_busy.reset();
        if !handle.request_context_render(id) {
            self.copy_busy_or_fail(cx);
        }
    }

    pub(super) fn copy_load_words(&mut self, cx: &mut Context<Self>) {
        if let Some(title) = self.detail.as_ref().map(|detail| detail.title.clone()) {
            self.copy_text(load_words(&title), None, cx);
        }
    }

    pub(super) fn copy_text(
        &mut self,
        text: String,
        shown: Option<Copied>,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        if let Some(button) = shown {
            self.copied
                .show(button, |view: &mut Self| &mut view.copied, cx);
        } else {
            self.copied.clear();
            cx.notify();
        }
    }

    pub(super) fn shows_copied(&self, button: Copied) -> bool {
        self.copied.shows(&button)
    }

    pub(crate) fn import_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.block_navigation_for_pending_edits(cx) || self.import_task.is_some() {
            return;
        }
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Import folder".into()),
        });
        let projects = self.projects.clone();
        let workspace = self.workspace.clone();
        self.import_task = Some(cx.spawn_in(window, async move |view, cx| {
            let chosen = chosen_paths(selection.await);
            let Ok(Some(folder)) = chosen
                .as_ref()
                .map(|paths| paths.as_ref().and_then(|paths| paths.first().cloned()))
            else {
                let _ = view.update(cx, |this, cx| {
                    this.import_task = None;
                    if let Err(error) = &chosen {
                        this.error = Some(user_operation_error("choose a folder", error).into());
                    }
                    cx.notify();
                });
                return;
            };
            let read_folder = folder.clone();
            let import = cx
                .background_spawn(async move { engine::context_import::read_folder(&read_folder) })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.import_task = None;
                match import {
                    Ok(import) if import.notes.is_empty() => {
                        this.error = Some("That folder has no text files to import.".into());
                        cx.notify();
                    }
                    Ok(import) => {
                        // The project the folder sits in, preferring the one the window shows.
                        let project = projects
                            .iter()
                            .filter(|project| {
                                engine::context_import::relative_inside(
                                    Path::new(&project.path),
                                    &folder,
                                )
                                .is_some()
                            })
                            .max_by_key(|project| {
                                matches!(&workspace, WorkspaceSelection::Project(id) if *id == project.id)
                            })
                            .cloned();
                        this.confirm_import(folder, import, project, window, cx);
                    }
                    Err(error) => {
                        this.error =
                            Some(format!("Couldn’t read that folder: {error}").into());
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn confirm_import(
        &mut self,
        folder: PathBuf,
        import: FolderImport,
        project: Option<domain::library::Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = folder
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Imported context")
            .to_owned();
        let size = crate::routes::usage::usage_presenters::tokens_label(import.token_count);
        let skipped = import_skip_summary(&import);
        let large = import.token_count > LARGE_IMPORT_TOKENS;
        let count = import.notes.len();
        let (question, buttons) = project.as_ref().map_or_else(
            || {
                (
                    copy_question(&title, count, &size),
                    vec![
                        gpui::PromptButton::cancel("Cancel"),
                        gpui::PromptButton::ok("Import"),
                    ],
                )
            },
            |project| {
                let (copy, reference) = if count == 1 {
                    ("Copy as a note", "Reference file")
                } else {
                    ("Copy as notes", "Reference files")
                };
                (
                    reference_question(&title, &project.name, count),
                    vec![
                        gpui::PromptButton::cancel("Cancel"),
                        gpui::PromptButton::new(copy),
                        gpui::PromptButton::ok(reference),
                    ],
                )
            },
        );
        if project.is_none() && !large && skipped.is_none() {
            self.save_import(title, import, None, None, window, cx);
            return;
        }
        let detail = [
            large.then(|| {
                format!(
                    "This is a large context ({size}) and every load will add it to the session."
                )
            }),
            skipped,
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
        let confirmation = window.prompt(
            gpui::PromptLevel::Info,
            &question,
            (!detail.is_empty()).then_some(detail.as_str()),
            &buttons,
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            let choice = confirmation.await.ok();
            let _ = view.update_in(cx, |this, window, cx| match (choice, &project) {
                (Some(2), Some(project)) => {
                    let prefix =
                        engine::context_import::relative_inside(Path::new(&project.path), &folder);
                    this.save_import(title, import, Some(project.id.clone()), prefix, window, cx);
                }
                (Some(1), Some(project)) => {
                    this.save_import(title, import, Some(project.id.clone()), None, window, cx);
                }
                (Some(1), None) => this.save_import(title, import, None, None, window, cx),
                _ => {}
            });
        })
        .detach();
    }

    fn save_import(
        &mut self,
        title: String,
        import: FolderImport,
        project_id: Option<String>,
        reference: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let mut save = ContextSave {
            title: Some(title),
            project_id,
            ..ContextSave::default()
        };
        match reference {
            Some(prefix) => {
                save.files = import
                    .paths()
                    .into_iter()
                    .map(|path| {
                        if prefix.is_empty() {
                            path
                        } else {
                            format!("{prefix}/{path}")
                        }
                    })
                    .collect();
            }
            None => save.notes = import.notes,
        }
        self.close_collection();
        self.submit_mutation(
            ContextMutation::Save {
                save,
                expected_updated_at: None,
            },
            window,
            cx,
        );
    }
}

fn chosen_paths(
    answer: Result<anyhow::Result<Option<Vec<PathBuf>>>, futures::channel::oneshot::Canceled>,
) -> Result<Option<Vec<PathBuf>>, String> {
    answer
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

fn split_inside(root: &Path, paths: &[PathBuf]) -> (Vec<String>, Vec<PathBuf>) {
    let mut inside = Vec::new();
    let mut outside = Vec::new();
    for path in paths {
        match engine::context_import::relative_inside(root, path) {
            Some(relative) if !relative.is_empty() => inside.push(relative),
            _ => outside.push(path.clone()),
        }
    }
    (inside, outside)
}

fn reference_question(title: &str, project: &str, count: usize) -> String {
    let files = counted(count, "file", "files");
    let (reads, copies) = if count == 1 {
        ("it as it is now", "it in as a note")
    } else {
        ("them as they are now", "them in as notes")
    };
    format!(
        "“{title}” is in the {project} project. Reference its {files} so the context always reads {reads}, or copy {copies}?"
    )
}

fn copy_question(title: &str, count: usize, size: &str) -> String {
    let files = counted(count, "file", "files");
    format!("Copy {files} ({size}) from “{title}” into a new context?")
}

fn import_skip_summary(import: &FolderImport) -> Option<String> {
    if import.skipped.is_empty() && import.ignored_count == 0 {
        return None;
    }
    let mut parts = Vec::new();
    if !import.skipped.is_empty() {
        let mut reasons = std::collections::BTreeMap::<&str, usize>::new();
        for (_, reason) in &import.skipped {
            *reasons.entry(reason.describe()).or_default() += 1;
        }
        let reasons = reasons
            .into_iter()
            .map(|(reason, count)| format!("{count} {reason}"))
            .collect::<Vec<_>>()
            .join(", ");
        let files = counted(import.skipped.len(), "file", "files");
        parts.push(format!("{files} ({reasons})"));
    }
    if import.ignored_count > 0 {
        parts.push(format!("{} hidden or ignored", import.ignored_count));
    }
    Some(format!("Left out {}.", parts.join(" and ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::context_import::SkipReason;

    #[test]
    fn an_import_asks_about_one_file_or_many() {
        assert_eq!(
            [1, 2].map(|count| copy_question("notes", count, "3k tokens")),
            [
                "Copy 1 file (3k tokens) from “notes” into a new context?",
                "Copy 2 files (3k tokens) from “notes” into a new context?",
            ]
        );
        assert_eq!(
            [1, 2].map(|count| reference_question("notes", "api", count)),
            [
                "“notes” is in the api project. Reference its 1 file so the context always reads it as it is now, or copy it in as a note?",
                "“notes” is in the api project. Reference its 2 files so the context always reads them as they are now, or copy them in as notes?",
            ]
        );
    }

    #[test]
    fn the_skip_summary_counts_reasons() {
        let mut import = FolderImport::default();
        assert_eq!(import_skip_summary(&import), None);
        import.skipped = vec![
            ("a.png".into(), SkipReason::NotText),
            ("b.png".into(), SkipReason::NotText),
            ("c.log".into(), SkipReason::TooLarge),
        ];
        import.ignored_count = 4;
        assert_eq!(
            import_skip_summary(&import).as_deref(),
            Some("Left out 3 files (2 not text, 1 too large) and 4 hidden or ignored.")
        );
    }

    #[test]
    fn picked_files_outside_the_project_are_left_out() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        std::fs::create_dir_all(root.path().join("src"))?;
        std::fs::write(root.path().join("src/lib.rs"), "")?;
        std::fs::write(elsewhere.path().join("x.md"), "")?;
        let (inside, outside) = split_inside(
            root.path(),
            &[
                root.path().join("src/lib.rs"),
                elsewhere.path().join("x.md"),
            ],
        );
        assert_eq!(inside, ["src/lib.rs"]);
        assert_eq!(outside, [elsewhere.path().join("x.md")]);
        Ok(())
    }
}
