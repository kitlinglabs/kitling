//! Export Library and Import Library: moving a whole Library to another Mac as one Library file
//! (`.kitling-library`), from Settings › General and from Setup's first step.
//!
//! Export asks where to save the file and writes it; Import asks for a file and imports it into
//! the open Library, which must be new. Each shows what happened on one status line under its
//! controls, in plain words.

use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::settings::settings_view::settings_row;
use crate::shell::desktop_shell::MutationState;
use desktop_ui::primitives::button::ClaimActivationKeys as _;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone, busy_line, status_line};
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{
    App, Context, Entity, IntoElement, PathPromptOptions, Render, Role, Subscription, Task, Window,
    div, prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, Disableable as _, IconName, h_flex, v_flex};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use std::path::{Path, PathBuf};

/// The Library file's extension, without the dot (`library_backend::library_file`'s).
const EXTENSION: &str = "kitling-library";

/// The name the save panel suggests.
const SUGGESTED_NAME: &str = "Kitling Library.kitling-library";

/// Where Setup's import offer says the file comes from, in the words Settings uses.
pub(crate) const EXPORT_HINT: &str = "On your other Mac: Settings → General → Export Library.";

/// Which way a Library file moves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Transfer {
    Export,
    Import,
}

/// Where the controls are shown, which decides which of them and their words.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Placement {
    /// Settings › General › Library: both Export and Import.
    Settings,
    /// Setup's first step: Import only, as the way to start from another Mac's Library.
    Setup,
}

/// What the last export or import did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum TransferStatus {
    #[default]
    Idle,
    Working(Transfer),
    /// Saved to the file of this name.
    Exported(String),
    Imported {
        resources: usize,
        sources: usize,
    },
    Failed(String),
}

/// The status line's words and tone, or `None` while there is nothing to say. Setup offers the
/// import only to someone moving from another Mac, so its success line says where they came from.
pub(crate) fn status_copy(status: &TransferStatus, placement: Placement) -> Option<(String, Tone)> {
    match status {
        TransferStatus::Idle => None,
        TransferStatus::Working(Transfer::Export) => {
            Some(("Saving your Library".to_owned(), Tone::Neutral))
        }
        TransferStatus::Working(Transfer::Import) => {
            Some(("Importing the Library file".to_owned(), Tone::Neutral))
        }
        TransferStatus::Exported(name) => Some((
            format!("Saved your Library to “{name}”. Import it on the other Mac."),
            Tone::Success,
        )),
        TransferStatus::Imported { resources, sources } => {
            let items = match resources {
                1 => "1 skill".to_owned(),
                count => format!("{count} skills"),
            };
            let sources = match sources {
                0 => String::new(),
                1 => " Kitling checks its 1 source for updates again.".to_owned(),
                count => format!(" Kitling checks their {count} sources for updates again."),
            };
            let from = match placement {
                Placement::Settings => "",
                Placement::Setup => " from your other Mac",
            };
            Some((format!("Imported {items}{from}.{sources}"), Tone::Success))
        }
        TransferStatus::Failed(message) => Some((message.clone(), Tone::Error)),
    }
}

/// What a failed export or import says: the Library's own sentence when it wrote one (a newer
/// file, a Library that is not new, a damaged file), otherwise a plain retry line.
pub(crate) fn failure_copy(transfer: Transfer, error: &LibraryMutationError) -> String {
    if let Some(sentence) = error.sentence_for_person() {
        return sentence.to_owned();
    }
    tracing::warn!(?transfer, %error, "Library file transfer failed");
    match transfer {
        Transfer::Export => "Couldn’t save your Library. Try again.".to_owned(),
        Transfer::Import => "Couldn’t import the Library file. Nothing was changed.".to_owned(),
    }
}

/// `path` with the Library file extension, added when the person typed a name without it.
pub(crate) fn with_extension(path: PathBuf) -> PathBuf {
    if path
        .extension()
        .is_some_and(|extension| extension == EXTENSION)
    {
        path
    } else {
        let mut name = path.file_name().map_or_default(ToOwned::to_owned);
        name.push(format!(".{EXTENSION}"));
        path.with_file_name(name)
    }
}

/// The file the sandbox answers the save and open panels with, in place of the native panels a
/// sandboxed run cannot show. Never set in the app.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub struct PanelAnswer(pub PathBuf);

#[cfg(any(test, feature = "test-support", feature = "verify"))]
impl gpui::Global for PanelAnswer {}

#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) fn panel_answer(cx: &App) -> Option<PathBuf> {
    cx.try_global::<PanelAnswer>()
        .map(|answer| answer.0.clone())
}

#[cfg(not(any(test, feature = "test-support", feature = "verify")))]
pub(crate) const fn panel_answer(_: &App) -> Option<PathBuf> {
    None
}

/// Asks for one folder (or, in the verify sandbox, takes its answer); New Folder is offered.
/// Resolves to `None` when the picker is dismissed and to the picker's failure message when it
/// cannot be shown.
pub(crate) fn choose_folder(
    prompt: &'static str,
    cx: &App,
) -> impl Future<Output = Result<Option<PathBuf>, String>> + use<> {
    let answer = panel_answer(cx);
    let selection = answer.is_none().then(|| {
        cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        })
    });
    async move {
        let Some(selection) = selection else {
            return Ok(answer);
        };
        match selection.await {
            Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
            Ok(Err(error)) => Err(error.to_string()),
            Err(error) => Err(error.to_string()),
        }
    }
}

/// The panel's answer: a path chosen, or the panel still open.
enum Chosen {
    Answered(PathBuf),
    Panel(futures::channel::oneshot::Receiver<anyhow::Result<Option<PathBuf>>>),
    OpenPanel(futures::channel::oneshot::Receiver<anyhow::Result<Option<Vec<PathBuf>>>>),
}

impl Chosen {
    /// The path chosen, `None` when the panel was dismissed, or why the panel failed.
    async fn path(self) -> Result<Option<PathBuf>, String> {
        match self {
            Self::Answered(path) => Ok(Some(path)),
            Self::Panel(receiver) => receiver
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string()),
            Self::OpenPanel(receiver) => Ok(receiver
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?
                .and_then(|paths| paths.into_iter().next())),
        }
    }
}

/// Export Library and Import Library controls with their status line.
pub(crate) struct LibraryFileView {
    library: Entity<LibrarySessionController>,
    mutation_state: Entity<MutationState>,
    placement: Placement,
    status: TransferStatus,
    /// The file panel in flight, then the transfer it started; dropped with the view.
    choosing: Option<Task<()>>,
    transfer: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl LibraryFileView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        placement: Placement,
        cx: &mut Context<Self>,
    ) -> Self {
        let mutation_state = library.read(cx).mutation_state().clone();
        let subscriptions = [
            cx.observe(&mutation_state, |_, _, cx| cx.notify()),
            cx.observe(&library, |_, _, cx| cx.notify()),
        ];
        Self {
            library,
            mutation_state,
            placement,
            status: TransferStatus::Idle,
            choosing: None,
            transfer: None,
            _subscriptions: subscriptions,
        }
    }

    fn available(&self, cx: &App) -> bool {
        self.library.read(cx).session().subscription().is_some()
            && !self.mutation_state.read(cx).is_busy()
            && !matches!(self.status, TransferStatus::Working(_))
    }

    fn choose(transfer: Transfer, cx: &App) -> Chosen {
        if let Some(answer) = panel_answer(cx) {
            return Chosen::Answered(answer);
        }
        match transfer {
            Transfer::Export => {
                let folder = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
                Chosen::Panel(cx.prompt_for_new_path(&folder, Some(SUGGESTED_NAME)))
            }
            Transfer::Import => Chosen::OpenPanel(cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Import".into()),
            })),
        }
    }

    /// Asks for the file, then exports to it or imports it.
    pub(crate) fn start(&mut self, transfer: Transfer, window: &Window, cx: &Context<Self>) {
        if !self.available(cx) {
            return;
        }
        let chosen = Self::choose(transfer, cx);
        self.choosing = Some(cx.spawn_in(window, async move |view, cx| {
            let path = match chosen.path().await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(error) => {
                    let _ = view.update(cx, |this, cx| {
                        this.status = TransferStatus::Failed(
                            crate::presenters::user_operation_error("choose a file", &error),
                        );
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = view.update_in(cx, |this, window, cx| this.run(transfer, path, window, cx));
        }));
    }

    fn run(&mut self, transfer: Transfer, path: PathBuf, window: &Window, cx: &mut Context<Self>) {
        if !self.available(cx) {
            return;
        }
        let mutation = match transfer {
            Transfer::Export => LibraryMutation::ExportPortablePackage {
                destination: with_extension(path),
            },
            Transfer::Import => LibraryMutation::ImportPortablePackage { file: path },
        };
        let Ok(operation) = self.library.read(cx).session().submit_mutation(mutation) else {
            self.status =
                TransferStatus::Failed("Your Library is busy. Try again in a moment.".to_owned());
            cx.notify();
            return;
        };
        let (admission, receiver) = operation.into_parts();
        let ticket = self.mutation_state.update(cx, MutationState::begin);
        self.status = TransferStatus::Working(transfer);
        cx.notify();
        self.transfer = Some(cx.spawn_in(window, async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled"));
            let _ = view.update_in(cx, |this, _, cx| {
                this.mutation_state
                    .update(cx, |state, cx| state.finish(ticket, cx));
                if !this.library.read(cx).session().same_library(admission) {
                    this.status = TransferStatus::Idle;
                    cx.notify();
                    return;
                }
                this.status = match result {
                    Ok(LibraryMutationUpdate::Completed {
                        outcome: MutationOutcome::PackageExported { destination },
                        ..
                    }) => {
                        TransferStatus::Exported(Path::new(&destination).file_name().map_or_else(
                            || destination.clone(),
                            |name| name.to_string_lossy().into_owned(),
                        ))
                    }
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome: MutationOutcome::PackageImported { resources, sources },
                        ..
                    }) => {
                        let library_route = this.library.read(cx).library_route().clone();
                        library_route.update(cx, |route, cx| {
                            route.accept_status(read_model);
                            cx.notify();
                        });
                        this.library
                            .update(cx, LibrarySessionController::request_library_resource_page);
                        TransferStatus::Imported { resources, sources }
                    }
                    Ok(LibraryMutationUpdate::Completed { .. }) => TransferStatus::Failed(
                        failure_copy(transfer, &LibraryMutationError::rejected("unexpected")),
                    ),
                    Ok(LibraryMutationUpdate::Error(error)) | Err(error) => {
                        TransferStatus::Failed(failure_copy(transfer, &error))
                    }
                };
                cx.notify();
            });
        }));
    }

    fn status_line(&self, cx: &App) -> Option<gpui::AnyElement> {
        let (copy, tone) = status_copy(&self.status, self.placement)?;
        Some(match (&self.status, tone) {
            (TransferStatus::Working(_), _) => {
                busy_line("library-file-status", copy, cx).into_any_element()
            }
            (_, Tone::Error) => {
                status_line("library-file-status", copy, tone, IconName::CircleX, cx)
                    .into_any_element()
            }
            _ => status_line("library-file-status", copy, tone, IconName::CircleCheck, cx)
                .into_any_element(),
        })
    }

    fn transfer_button(
        &self,
        transfer: Transfer,
        label: &'static str,
        role: ButtonRole,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = match transfer {
            Transfer::Export => "export-library",
            Transfer::Import => "import-library",
        };
        app_button(id, role)
            .label(label)
            .claim_activation_keys(true)
            .loading(self.status == TransferStatus::Working(transfer))
            .disabled(!self.available(cx))
            .on_click(cx.listener(move |this, _, window, cx| this.start(transfer, window, cx)))
    }
}

impl Render for LibraryFileView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status_line(cx);
        match self.placement {
            Placement::Settings => v_flex()
                .gap_2()
                .child(settings_row(
                    "library-file-group",
                    "Move to another Mac",
                    "Save your Library as one file, then import it into a new Library on the \
                     other Mac.",
                    // Stacked, so the pair fits beside the description at every width.
                    v_flex()
                        .gap_2()
                        .items_end()
                        .child(self.transfer_button(
                            Transfer::Export,
                            "Export Library",
                            ButtonRole::Neutral,
                            cx,
                        ))
                        .child(self.transfer_button(
                            Transfer::Import,
                            "Import Library",
                            ButtonRole::Neutral,
                            cx,
                        )),
                ))
                .children(status)
                .into_any_element(),
            // Once a Library came in, only the line saying so stays: a second import into it
            // could only be refused.
            Placement::Setup if matches!(self.status, TransferStatus::Imported { .. }) => v_flex()
                .id("setup-library-file")
                .children(status)
                .into_any_element(),
            Placement::Setup => v_flex()
                .id("setup-library-file")
                .gap_2()
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .flex_wrap()
                        .child(div().text_sm().child("Moving from another Mac?"))
                        .child(self.transfer_button(
                            Transfer::Import,
                            "Import a Library file",
                            ButtonRole::Neutral,
                            cx,
                        )),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .id("setup-library-file-hint")
                        .test_support()
                        .role(Role::Note)
                        .aria_label(EXPORT_HINT)
                        .child(EXPORT_HINT),
                )
                .children(status)
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_line_says_what_happened_in_plain_words() {
        use Placement::{Settings, Setup};
        let cases = [
            (TransferStatus::Idle, Settings, None),
            (
                TransferStatus::Working(Transfer::Export),
                Settings,
                Some(("Saving your Library", Tone::Neutral)),
            ),
            (
                TransferStatus::Working(Transfer::Import),
                Setup,
                Some(("Importing the Library file", Tone::Neutral)),
            ),
            (
                TransferStatus::Exported("Kitling Library.kitling-library".to_owned()),
                Settings,
                Some((
                    "Saved your Library to “Kitling Library.kitling-library”. Import it on the \
                     other Mac.",
                    Tone::Success,
                )),
            ),
            (
                TransferStatus::Imported {
                    resources: 1,
                    sources: 0,
                },
                Settings,
                Some(("Imported 1 skill.", Tone::Success)),
            ),
            (
                TransferStatus::Imported {
                    resources: 12,
                    sources: 2,
                },
                Settings,
                Some((
                    "Imported 12 skills. Kitling checks their 2 sources for updates again.",
                    Tone::Success,
                )),
            ),
            // Setup offers the import to someone moving from another Mac, and says so.
            (
                TransferStatus::Imported {
                    resources: 12,
                    sources: 1,
                },
                Setup,
                Some((
                    "Imported 12 skills from your other Mac. Kitling checks its 1 source for \
                     updates again.",
                    Tone::Success,
                )),
            ),
            (
                TransferStatus::Failed("This Library already has skills.".to_owned()),
                Setup,
                Some(("This Library already has skills.", Tone::Error)),
            ),
        ];
        for (status, placement, expected) in cases {
            let copy = status_copy(&status, placement);
            assert_eq!(
                copy.as_ref().map(|(text, tone)| (text.as_str(), *tone)),
                expected,
                "{status:?} in {placement:?}"
            );
        }
    }

    #[test]
    fn a_failure_shows_the_librarys_own_sentence_or_a_plain_retry_line() {
        let refused = LibraryMutationError::refused_for_person(
            "This Library already has skills. Import into a new Library.",
        );
        assert_eq!(
            failure_copy(Transfer::Import, &refused),
            "This Library already has skills. Import into a new Library."
        );
        let technical = LibraryMutationError::outcome_unknown("SQLite authoring failed: disk I/O");
        assert_eq!(
            failure_copy(Transfer::Export, &technical),
            "Couldn’t save your Library. Try again."
        );
        assert_eq!(
            failure_copy(Transfer::Import, &technical),
            "Couldn’t import the Library file. Nothing was changed."
        );
    }

    #[test]
    fn a_typed_name_gets_the_library_file_extension() {
        assert_eq!(
            with_extension(PathBuf::from("/tmp/Moved")),
            PathBuf::from("/tmp/Moved.kitling-library")
        );
        assert_eq!(
            with_extension(PathBuf::from("/tmp/Moved.kitling-library")),
            PathBuf::from("/tmp/Moved.kitling-library")
        );
    }
}
