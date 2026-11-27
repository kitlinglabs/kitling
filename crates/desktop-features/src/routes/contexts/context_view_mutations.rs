//! Context changes requested from the Contexts route: naming, describing, deleting, files,
//! importing a folder, copying, and submitting.

use super::{ContextView, Copied, load_command, load_words};
use crate::features::collection_route::StackedPane;
use crate::presenters::user_operation_error;
use desktop_app::workspace_selection::WorkspaceSelection;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use domain::content_proposal::ContextSave;
use engine::context_import::{FolderImport, LARGE_IMPORT_TOKENS};
use engine::contexts::{ContextMutation, ContextMutationOutcome};
use gpui::{Context, PathPromptOptions, Role, Window, div, prelude::*, px};
use gpui_component::{
    WindowExt as _,
    input::{Input, InputState},
};
use std::path::{Path, PathBuf};

/// How long the Copy buttons show their check.
const COPIED_CHECK_DURATION: std::time::Duration = std::time::Duration::from_secs(2);

impl ContextView {
    pub(super) fn open_name_dialog(
        &mut self,
        title: &'static str,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        mutation: impl Fn(String) -> ContextMutation + 'static,
    ) {
        self.open_text_dialog(
            title,
            "Name (required)",
            initial,
            true,
            window,
            cx,
            mutation,
        );
    }

    /// Asks for one line of text, then submits `mutation` with it. A `required` field refuses an
    /// empty value.
    #[allow(
        clippy::too_many_arguments,
        reason = "one dialog builder shared by names and descriptions"
    )]
    pub(super) fn open_text_dialog(
        &mut self,
        title: &'static str,
        placeholder: &'static str,
        initial: &str,
        required: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        mutation: impl Fn(String) -> ContextMutation + 'static,
    ) {
        if self.block_navigation_for_pending_edits(cx) {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(initial)
                .placeholder(placeholder)
        });
        let view = cx.entity();
        let mutation = std::rc::Rc::new(mutation);
        // The dialog outlives a Library switch; its Save acts only on the Library it opened in.
        let library = self.authoring.library();
        let focused_input = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let input_for_save = input.clone();
            let view = view.clone();
            let mutation = mutation.clone();
            dialog
                .title(title)
                .accessibility_label(title)
                .w(px(440.))
                .close_button(false)
                .overlay_closable(false)
                .child(
                    div()
                        .id("context-text-dialog")
                        .role(Role::Group)
                        .aria_label(title)
                        // Room for the field's focus ring, which the dialog body would clip.
                        .py_1()
                        .child(Input::new(&input).aria_label(placeholder)),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            app_button("cancel-context-text", ButtonRole::Neutral)
                                .label("Cancel")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(
                                        Box::new(gpui_component::dialog::Cancel),
                                        cx,
                                    );
                                }),
                        )
                        .child(
                            app_button("save-context-text", ButtonRole::Primary)
                                .label("Save")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(
                                        Box::new(gpui_component::dialog::Confirm {
                                            secondary: false,
                                        }),
                                        cx,
                                    );
                                }),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let text = input_for_save.read(cx).value().trim().to_owned();
                    if required && text.is_empty() {
                        input_for_save.update(cx, |input, cx| input.focus(window, cx));
                        return false;
                    }
                    view.update(cx, |this, cx| {
                        if !this.authoring.is_library(library) {
                            // Kept open, so the typed text can still be copied before Cancel.
                            window.push_notification(
                                gpui_component::notification::Notification::error(
                                    "You switched to another Library. Nothing was saved.",
                                ),
                                cx,
                            );
                            return false;
                        }
                        this.submit_mutation(mutation(text), window, cx)
                    })
                })
        });
        // The field takes focus as the dialog opens, so typing goes straight into it.
        focused_input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Deletes the open note after confirmation.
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

    /// Deletes the open Context after confirmation.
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
        let Some(receiver) = handle.mutate_context(mutation) else {
            self.error = Some("The Context mutation queue is full. Try again in a moment.".into());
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
                            this.close_collection();
                            this.selected_collection_id = Some(id);
                            // A new or imported Context opens where the person can see it.
                            this.stacked_pane = StackedPane::Detail;
                        }
                        this.set_detail(Some(std::sync::Arc::new(collection)));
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

    /// Asks for files in the open Context's project folder and references them.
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
                if !outside.is_empty() {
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
                if inside.is_empty() {
                    return;
                }
                let current = collection
                    .files
                    .iter()
                    .map(|file| file.path.as_str())
                    .collect::<std::collections::HashSet<_>>();
                let files = inside
                    .into_iter()
                    .filter(|path| !current.contains(path.as_str()))
                    .collect::<Vec<_>>();
                if files.is_empty() {
                    return;
                }
                this.submit_mutation(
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

    /// Copies the open Context as it loads into a session, reading its files now.
    pub(super) fn copy_context(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_collection_id.clone() else {
            return;
        };
        let Some(handle) = self.collections.request_handle().cloned() else {
            return;
        };
        // Files may have changed since the last render, so render again and copy that.
        self.pending_copy = true;
        self.copy_busy.reset();
        if !handle.request_context_render(id) {
            self.copy_busy_or_fail(cx);
        }
    }

    /// Copies the slash command that loads the open Context in an AI harness.
    pub(super) fn copy_load_command(&mut self, cx: &mut Context<Self>) {
        if let Some(slug) = self.detail.as_ref().map(|detail| detail.slug.clone()) {
            self.copy_text(load_command(&slug), Some(Copied::Command), cx);
        }
    }

    /// Copies the plain words that load the open Context in a harness other than Claude Code.
    pub(super) fn copy_load_words(&mut self, cx: &mut Context<Self>) {
        if let Some(title) = self.detail.as_ref().map(|detail| detail.title.clone()) {
            self.copy_text(load_words(&title), None, cx);
        }
    }

    /// Copies `text`; the header button `shown`, if any, shows a check for a moment.
    pub(super) fn copy_text(
        &mut self,
        text: String,
        shown: Option<Copied>,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.copied = shown.map(|button| {
            let reset = cx.spawn(async move |view, cx| {
                cx.background_executor().timer(COPIED_CHECK_DURATION).await;
                let _ = view.update(cx, |this, cx| {
                    this.copied = None;
                    cx.notify();
                });
            });
            (button, reset)
        });
        cx.notify();
    }

    pub(super) fn shows_copied(&self, button: Copied) -> bool {
        self.copied
            .as_ref()
            .is_some_and(|(shown, _)| *shown == button)
    }

    /// Asks for a folder and turns its text files into a new Context. A folder inside a
    /// registered project can instead be referenced in place.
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

    /// Asks how to import a folder that is large or inside a project, then saves it.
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
        let size = crate::presenters::token_label(import.token_count);
        let skipped = import_skip_summary(&import);
        let large = import.token_count > LARGE_IMPORT_TOKENS;
        let (question, buttons): (String, Vec<gpui::PromptButton>) = match &project {
            Some(project) => (
                format!(
                    "“{title}” is in the {} project. Reference its {} files so the context always reads them as they are now, or copy them in as notes?",
                    project.name,
                    import.notes.len()
                ),
                vec![
                    gpui::PromptButton::cancel("Cancel"),
                    gpui::PromptButton::new("Copy as notes"),
                    gpui::PromptButton::ok("Reference files"),
                ],
            ),
            None => (
                format!(
                    "Copy {} files ({size}) from “{title}” into a new context?",
                    import.notes.len()
                ),
                vec![
                    gpui::PromptButton::cancel("Cancel"),
                    gpui::PromptButton::ok("Import"),
                ],
            ),
        };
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

    /// Saves an imported folder as a new Context: its files as notes, or, with `reference`
    /// holding the folder's path inside the project, as file references.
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

/// The file panel's answer: the paths chosen, `None` when it was dismissed, or why it failed.
fn chosen_paths(
    answer: Result<anyhow::Result<Option<Vec<PathBuf>>>, futures::channel::oneshot::Canceled>,
) -> Result<Option<Vec<PathBuf>>, String> {
    answer
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

/// The picked paths inside `root`, relative to it, and those outside it.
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

/// "Left out 2 files (1 not text, 1 too large) and 4 hidden or ignored.", or `None`.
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
        let count = import.skipped.len();
        parts.push(format!(
            "{count} {} ({reasons})",
            if count == 1 { "file" } else { "files" }
        ));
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
