//! The screen a window shows in place of its sidebar and pages while its Library can't be opened,
//! or while an open runs past [`SLOW_OPEN`].
//!
//! It uses Setup's frame (the brand row, a left column, a footer under a divider) because every
//! page in the sidebar needs the Library. Settings, Check for Updates, Help and Quit stay in the
//! app menu, and Settings shows over it. There is one screen per cause, each with only the button
//! that helps; a Library that is open elsewhere is waited for, never asked about.

use crate::actions::{CheckForUpdates, RefreshStatus, StartNewLibrary};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::setup::setup_view::{CONTENT_MAX_WIDTH, brand_row};
use desktop_app::library_session::{LibraryErrorCause, LibraryOpen};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::heading::heading;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FocusHandle, Render, Role, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _, h_flex, spinner::Spinner, v_flex,
};
use runtime::errors::SupervisorError;
use std::time::Duration;

/// How long an open runs before the window says it is opening. A normal launch opens sooner,
/// so it never flashes this screen.
pub(crate) const SLOW_OPEN: Duration = Duration::from_millis(400);

/// What the verify sandbox shows in place of a frame's Library folder. Never set in the app.
///
/// The real folder's path names the checkout and the run, so showing it would make a screenshot
/// of the details differ in every checkout.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub struct ShownLibraryFolder {
    /// The frame's Library folder.
    pub folder: std::path::PathBuf,
    /// What the details show for it.
    pub shown: &'static str,
}

#[cfg(any(test, feature = "test-support", feature = "verify"))]
impl gpui::Global for ShownLibraryFolder {}

/// `detail` with the sandbox's Library folder replaced by what it shows instead.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
fn shown_detail(detail: String, cx: &gpui::App) -> String {
    match cx.try_global::<ShownLibraryFolder>() {
        Some(shown) => detail.replace(&shown.folder.display().to_string(), shown.shown),
        None => detail,
    }
}

#[cfg(not(any(test, feature = "test-support", feature = "verify")))]
const fn shown_detail(detail: String, _: &gpui::App) -> String {
    detail
}

/// Which screen shows in place of the window's pages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UnavailableScreen {
    /// The open has run past [`SLOW_OPEN`].
    Opening,
    /// Another copy of Kitling, or the `kitling` command, owns the Library. Kitling waits.
    InUse,
    /// A newer Kitling has used the Library.
    NewerKitling,
    /// The Library sits in a folder a sync service mirrors (only through `--data-dir`).
    SyncedFolder,
    /// Anything else: a damaged database, a full disk, broken permissions, no home folder.
    CouldNotOpen,
}

impl UnavailableScreen {
    /// The screen for the window's open. While an open runs it keeps `previous`, the screen of
    /// the failure being retried, so Try again or a wait never flashes the pages in between.
    pub(crate) const fn of(
        open: &LibraryOpen,
        slow_open: bool,
        previous: Option<Self>,
    ) -> Option<Self> {
        match open.error_page() {
            Some(LibraryErrorCause::Registration(error)) => Some(Self::for_error(error)),
            Some(LibraryErrorCause::NoLibrary) => Some(Self::CouldNotOpen),
            None if open.is_registering() => match previous {
                Some(previous) => Some(previous),
                None if slow_open => Some(Self::Opening),
                None => None,
            },
            None => None,
        }
    }

    /// The screen for a failed open's `error`.
    pub(crate) const fn for_error(error: &SupervisorError) -> Self {
        match error {
            SupervisorError::LibraryInUse(_) => Self::InUse,
            SupervisorError::NewerLibrary(_) => Self::NewerKitling,
            SupervisorError::SyncedFolder(_) => Self::SyncedFolder,
            _ => Self::CouldNotOpen,
        }
    }

    /// The title and the line under it.
    pub(crate) const fn copy(self) -> (&'static str, &'static str) {
        match self {
            Self::Opening => ("Opening your Library…", ""),
            Self::InUse => (
                "Your Library is open somewhere else",
                "Another copy of Kitling or the kitling command is using it. When that closes, your Library opens here.",
            ),
            Self::NewerKitling => (
                "Update Kitling to open your Library",
                "A newer version of Kitling has used this Library. This version can’t read it.",
            ),
            Self::SyncedFolder => (
                "Kitling can’t keep its Library in a synced folder",
                "Sync services can damage it. Open Kitling without --data-dir to use the Library on this Mac.",
            ),
            Self::CouldNotOpen => (
                "Kitling couldn’t open your Library",
                "Your files are still on this Mac. Try again, or start a new Library and keep this one aside.",
            ),
        }
    }
}

/// The screen's view. It follows the Library session and draws whatever screen it is in.
pub(crate) struct LibraryUnavailableView {
    library: Entity<LibrarySessionController>,
    /// The shell root's handle: the buttons' actions go there, whatever holds focus.
    shell_focus: FocusHandle,
    /// The screen's main button, focused when the screen appears.
    main_focus: FocusHandle,
    /// Show details, focused when the screen has no main button.
    details_focus: FocusHandle,
    details_open: bool,
    _library: Subscription,
}

impl LibraryUnavailableView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        shell_focus: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let observed = cx.observe(&library, |_, _, cx| cx.notify());
        Self {
            library,
            shell_focus,
            main_focus: cx.focus_handle(),
            details_focus: cx.focus_handle(),
            details_open: false,
            _library: observed,
        }
    }

    /// Focuses the screen's main button, or Show details when it has none, so Return or Space
    /// acts on what the screen asks. Details start closed each time the screen appears. The
    /// opening screen has nothing to focus.
    pub(crate) fn focus_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.details_open = false;
        let library = self.library.read(cx);
        let handle = match library.unavailable_screen() {
            None | Some(UnavailableScreen::Opening) => None,
            Some(UnavailableScreen::NewerKitling) => Some(&self.main_focus),
            Some(UnavailableScreen::CouldNotOpen) if library.data_root().is_some() => {
                Some(&self.main_focus)
            }
            Some(_) => Some(&self.details_focus),
        };
        if let Some(handle) = handle {
            handle.focus(window, cx);
        }
        cx.notify();
    }

    fn dispatch(&self, action: &dyn gpui::Action, window: &mut Window, cx: &mut gpui::App) {
        self.shell_focus.dispatch_action(action, window, cx);
    }

    fn actions(&self, screen: UnavailableScreen, cx: &Context<Self>) -> Option<AnyElement> {
        let has_root = self.library.read(cx).data_root().is_some();
        let row = h_flex()
            .id("library-unavailable-actions")
            .gap_2()
            .items_center();
        match screen {
            UnavailableScreen::NewerKitling => Some(
                row.child(
                    app_button("library-check-for-updates", ButtonRole::Primary)
                        .label("Check for updates")
                        .track_focus(&self.main_focus)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dispatch(&CheckForUpdates, window, cx);
                        })),
                )
                .into_any_element(),
            ),
            UnavailableScreen::CouldNotOpen if has_root => Some(
                row.child(
                    app_button("retry-library-open", ButtonRole::Primary)
                        .label("Try again")
                        .icon(IconName::Redo2)
                        .track_focus(&self.main_focus)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dispatch(&RefreshStatus, window, cx);
                        })),
                )
                .child(
                    app_button("start-new-library", ButtonRole::Neutral)
                        .label("Start a new Library…")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dispatch(&StartNewLibrary, window, cx);
                        })),
                )
                .into_any_element(),
            ),
            UnavailableScreen::InUse => Some(
                h_flex()
                    .id("library-unavailable-waiting")
                    .role(Role::Status)
                    .aria_label("Waiting for it to close")
                    .gap_2()
                    .items_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(Spinner::new().small())
                    .child("Waiting for it to close…")
                    .into_any_element(),
            ),
            UnavailableScreen::Opening
            | UnavailableScreen::SyncedFolder
            | UnavailableScreen::CouldNotOpen => None,
        }
    }

    fn details(&self, cx: &Context<Self>) -> AnyElement {
        let library = self.library.read(cx);
        let detail = shown_detail(library.unavailable_detail(), cx);
        let root = library.data_root().map(std::path::Path::to_path_buf);
        let copied = detail.clone();
        v_flex()
            .id("library-unavailable-details")
            .max_w(px(560.))
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                div()
                    .id("library-unavailable-detail")
                    .role(Role::Paragraph)
                    .aria_label(SharedString::from(detail.clone()))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(detail),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        app_button("copy-library-details", ButtonRole::Neutral)
                            .label("Copy details")
                            .icon(IconName::Copy)
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                            }),
                    )
                    .when_some(root, |this, root| {
                        this.child(
                            app_button("show-library-in-finder", ButtonRole::Neutral)
                                .label(if cfg!(target_os = "macos") {
                                    "Show in Finder"
                                } else {
                                    "Show in folder"
                                })
                                .on_click(move |_, _, cx| cx.reveal_path(&root)),
                        )
                    }),
            )
            .into_any_element()
    }

    fn footer(&self, cx: &Context<Self>) -> AnyElement {
        let (label, icon) = if self.details_open {
            ("Hide details", IconName::ChevronUp)
        } else {
            ("Show details", IconName::ChevronDown)
        };
        h_flex()
            .id("library-unavailable-footer")
            .border_t_1()
            .border_color(cx.theme().border)
            .py_4()
            .justify_end()
            .child(
                app_button("library-unavailable-details-toggle", ButtonRole::Neutral)
                    .label(label)
                    .icon(icon)
                    .track_focus(&self.details_focus)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.details_open = !this.details_open;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

impl Render for LibraryUnavailableView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let screen = self.library.read(cx).unavailable_screen();
        let frame = v_flex()
            .id("library-unavailable")
            .role(Role::Main)
            .size_full()
            .min_h_0()
            .items_center()
            .bg(cx.theme().background);
        let Some(screen) = screen else {
            return frame.into_any_element();
        };
        let (title, body) = screen.copy();
        let column = v_flex()
            .size_full()
            .min_h_0()
            .max_w(px(CONTENT_MAX_WIDTH + 144.))
            .px(px(72.))
            .pt_6()
            .child(brand_row(cx));
        if screen == UnavailableScreen::Opening {
            return frame
                .aria_label(title)
                .child(
                    column.child(
                        h_flex()
                            .id("library-opening")
                            .role(Role::Status)
                            .aria_label(title)
                            .mt_10()
                            .gap_2()
                            .items_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(Spinner::new().small())
                            .child(title),
                    ),
                )
                .into_any_element();
        }
        let message = v_flex()
            .id("library-unavailable-message")
            .role(Role::Alert)
            .aria_label(SharedString::from(format!("{title} {body}")))
            .gap_2()
            .max_w(px(640.))
            .child(
                heading("library-unavailable-heading", title, 1)
                    .text_3xl()
                    .font_bold(),
            )
            .child(
                div()
                    .text_base()
                    .text_color(cx.theme().muted_foreground)
                    .child(body),
            );
        frame
            .aria_label(title)
            .child(
                column
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .pt_10()
                            .gap_6()
                            .child(message)
                            .children(self.actions(screen, cx))
                            .when(self.details_open, |this| this.child(self.details(cx))),
                    )
                    .child(self.footer(cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::UnavailableScreen;
    use desktop_app::library_session::LibraryOpen;
    use runtime::errors::SupervisorError;

    fn failed(error: SupervisorError) -> LibraryOpen {
        let mut open = LibraryOpen::default();
        open.begin_registration();
        open.registration_failed(error);
        open
    }

    /// Each blocking cause has its own screen, and anything unrecognised is "couldn't open".
    #[test]
    fn each_cause_shows_its_screen() {
        for (error, screen) in [
            (
                SupervisorError::LibraryInUse("held".into()),
                UnavailableScreen::InUse,
            ),
            (
                SupervisorError::NewerLibrary("schema 99".into()),
                UnavailableScreen::NewerKitling,
            ),
            (
                SupervisorError::SyncedFolder("/Users/someone/Dropbox/Kitling".into()),
                UnavailableScreen::SyncedFolder,
            ),
            (
                SupervisorError::LibraryUnavailable("malformed".into()),
                UnavailableScreen::CouldNotOpen,
            ),
            (
                SupervisorError::WatchUnavailable("no watcher".into()),
                UnavailableScreen::CouldNotOpen,
            ),
        ] {
            assert_eq!(
                UnavailableScreen::of(&failed(error.clone()), false, None),
                Some(screen),
                "{error}"
            );
        }
        assert_eq!(
            UnavailableScreen::of(&LibraryOpen::no_library(), false, None),
            Some(UnavailableScreen::CouldNotOpen)
        );
    }

    /// A failure that doesn't block the Library leaves the pages showing, with their banner.
    #[test]
    fn a_failure_that_does_not_block_shows_no_screen() {
        let open = failed(SupervisorError::CoordinatorUnavailable("busy".into()));
        assert_eq!(UnavailableScreen::of(&open, true, None), None);
    }

    /// An open shows the pages unless it runs long; a retry keeps the screen it is retrying, so
    /// nothing flashes between attempts.
    #[test]
    fn an_open_shows_opening_only_when_slow_and_a_retry_keeps_its_screen() {
        let mut open = LibraryOpen::default();
        open.begin_registration();
        assert_eq!(UnavailableScreen::of(&open, false, None), None);
        assert_eq!(
            UnavailableScreen::of(&open, true, None),
            Some(UnavailableScreen::Opening)
        );
        assert_eq!(
            UnavailableScreen::of(&open, true, Some(UnavailableScreen::InUse)),
            Some(UnavailableScreen::InUse)
        );
        open.attached();
        assert_eq!(
            UnavailableScreen::of(&open, true, Some(UnavailableScreen::InUse)),
            None
        );
    }
}
