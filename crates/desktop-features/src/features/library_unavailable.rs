//! The screen a window shows in place of its sidebar and pages while its Library can't be opened,
//! or while an open runs past [`SLOW_OPEN`].
//!
//! It uses Setup's frame (the brand row, a left column, a footer under a divider) because every
//! page in the sidebar needs the Library. Settings, Check for Updates, Help and Quit stay in the
//! app menu, and Settings shows over it. There is one screen per cause, each with only the button
//! that helps; a Library that is open elsewhere is waited for, never asked about.

use crate::actions::{CheckForUpdates, RefreshStatus, StartNewLibrary};
use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::routes::setup::setup_view::{CONTENT_MAX_WIDTH, brand_row};
use desktop_app::library_session::{LibraryErrorCause, LibraryOpen};
use desktop_ui::primitives::button::{ButtonRole, button as app_button, disclosure_button};
use desktop_ui::primitives::heading::heading;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FocusHandle, Render, Role, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _, h_flex, spinner::Spinner, v_flex,
};
use runtime::errors::SupervisorError;
use std::path::{Path, PathBuf};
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
    pub folder: std::path::PathBuf,
    pub shown: &'static str,
}

#[cfg(any(test, feature = "test-support", feature = "verify"))]
impl gpui::Global for ShownLibraryFolder {}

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UnavailableScreen {
    Opening,
    InUse,
    NewerKitling,
    SyncedFolder,
    CouldNotOpen,
}

/// What the desktop shell renders for the Library's open state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LibraryGate {
    /// Registration is in flight within [`SLOW_OPEN`]: paint only the bare window canvas so fast
    /// launches open directly into the workspace without flashing premature chrome or a spinner.
    OpeningQuiet,
    /// Registration ran past [`SLOW_OPEN`] or failed with a blocking cause: show
    /// [`LibraryUnavailableView`] inside the bare window frame.
    Unavailable(UnavailableScreen),
    /// The Library is open (or unbacked in tests, or failed with a non-blocking error): show the
    /// workspace shell.
    Workspace,
}

impl LibraryGate {
    /// Computes the gate for the window's open. While a retry runs, `previous` stays on screen so
    /// Try again or an `InUse` backoff never flashes the bare canvas or workspace in between.
    pub(crate) const fn of(
        open: &LibraryOpen,
        slow_open: bool,
        previous: Option<UnavailableScreen>,
    ) -> Self {
        match open.error_page() {
            Some(LibraryErrorCause::Registration(error)) => {
                Self::Unavailable(UnavailableScreen::for_error(error))
            }
            Some(LibraryErrorCause::NoLibrary) => {
                Self::Unavailable(UnavailableScreen::CouldNotOpen)
            }
            None if open.is_registering() => match previous {
                Some(previous) => Self::Unavailable(previous),
                None if slow_open => Self::Unavailable(UnavailableScreen::Opening),
                None => Self::OpeningQuiet,
            },
            None => Self::Workspace,
        }
    }

    pub(crate) const fn unavailable_screen(self) -> Option<UnavailableScreen> {
        match self {
            Self::Unavailable(screen) => Some(screen),
            Self::OpeningQuiet | Self::Workspace => None,
        }
    }
}

/// Fine-grained reactive gate state observed by `KitlingDesktop` and `LibraryUnavailableView` so
/// routine Library status and query notifications do not wake frame-level observers. It holds
/// everything the screen shows, so the screen redraws whenever any of it changes: a retry that
/// fails for another reason keeps the screen but changes its details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LibraryGateState {
    gate: LibraryGate,
    data_root: Option<PathBuf>,
    /// What Copy details copies, while the gate shows a screen.
    detail: Option<String>,
}

impl LibraryGateState {
    pub(crate) fn new(open: &LibraryOpen, gate: LibraryGate, data_root: Option<&Path>) -> Self {
        Self {
            gate,
            data_root: data_root.map(Path::to_path_buf),
            detail: Self::detail_for(open, gate, data_root),
        }
    }

    fn detail_for(
        open: &LibraryOpen,
        gate: LibraryGate,
        data_root: Option<&Path>,
    ) -> Option<String> {
        gate.unavailable_screen()
            .map(|_| unavailable_detail(open, data_root))
    }

    pub(crate) const fn gate(&self) -> LibraryGate {
        self.gate
    }

    pub(crate) const fn unavailable_screen(&self) -> Option<UnavailableScreen> {
        self.gate.unavailable_screen()
    }

    pub(crate) fn sync(
        &mut self,
        open: &LibraryOpen,
        gate: LibraryGate,
        data_root: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        let detail = Self::detail_for(open, gate, data_root);
        if self.gate != gate || self.data_root.as_deref() != data_root || self.detail != detail {
            self.gate = gate;
            self.data_root = data_root.map(Path::to_path_buf);
            self.detail = detail;
            cx.notify();
        }
    }
}

/// Why the Library could not open, its folder, and this Kitling's version: the screen's details.
fn unavailable_detail(open: &LibraryOpen, data_root: Option<&Path>) -> String {
    let failure = match open.error_page() {
        Some(LibraryErrorCause::Registration(error)) => error.to_string(),
        Some(LibraryErrorCause::NoLibrary) => {
            "there is no Library folder: HOME is not set".to_owned()
        }
        None => "the Library is opening".to_owned(),
    };
    let folder =
        data_root.map_or_else(|| "no folder".to_owned(), |root| root.display().to_string());
    format!(
        "{failure}\n{folder} (Kitling {})",
        env!("CARGO_PKG_VERSION")
    )
}

impl UnavailableScreen {
    pub(crate) const fn for_error(error: &SupervisorError) -> Self {
        match error {
            SupervisorError::LibraryInUse(_) => Self::InUse,
            SupervisorError::NewerLibrary(_) => Self::NewerKitling,
            SupervisorError::SyncedFolder(_) => Self::SyncedFolder,
            _ => Self::CouldNotOpen,
        }
    }

    pub(crate) const fn copy(self) -> (&'static str, &'static str) {
        match self {
            Self::Opening => ("Opening your Library", ""),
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

pub(crate) struct LibraryUnavailableView {
    gate: Entity<LibraryGateState>,
    shell_focus: FocusHandle,
    main_focus: FocusHandle,
    details_focus: FocusHandle,
    details_open: bool,
    _gate: Subscription,
}

impl LibraryUnavailableView {
    pub(crate) fn new(
        gate: Entity<LibraryGateState>,
        shell_focus: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let observed = cx.observe(&gate, |_, _, cx| cx.notify());
        Self {
            gate,
            shell_focus,
            main_focus: cx.focus_handle(),
            details_focus: cx.focus_handle(),
            details_open: false,
            _gate: observed,
        }
    }

    pub(crate) fn focus_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.details_open = false;
        let state = self.gate.read(cx);
        let has_root = state.data_root.is_some();
        let handle = match state.unavailable_screen() {
            None | Some(UnavailableScreen::Opening) => None,
            Some(UnavailableScreen::NewerKitling) => Some(self.main_focus.clone()),
            Some(UnavailableScreen::CouldNotOpen) if has_root => Some(self.main_focus.clone()),
            Some(_) => Some(self.details_focus.clone()),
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
        let has_root = self.gate.read(cx).data_root.is_some();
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
                        .label(TRY_AGAIN)
                        .icon(IconName::Redo2)
                        .track_focus(&self.main_focus)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dispatch(&RefreshStatus, window, cx);
                        })),
                )
                .child(
                    app_button("start-new-library", ButtonRole::Neutral)
                        .label("Start a new Library")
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
                    .child("Waiting for it to close")
                    .into_any_element(),
            ),
            UnavailableScreen::Opening
            | UnavailableScreen::SyncedFolder
            | UnavailableScreen::CouldNotOpen => None,
        }
    }

    fn details(&self, cx: &Context<Self>) -> AnyElement {
        let state = self.gate.read(cx);
        let detail = shown_detail(state.detail.clone().unwrap_or_default(), cx);
        let root = state.data_root.clone();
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
                    .test_support()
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
        let label = if self.details_open {
            "Hide details"
        } else {
            "Show details"
        };
        h_flex()
            .id("library-unavailable-footer")
            .border_t_1()
            .border_color(cx.theme().border)
            .py_4()
            .justify_end()
            .child(
                disclosure_button(
                    "library-unavailable-details-toggle",
                    label,
                    self.details_open,
                    cx,
                )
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
        let screen = self.gate.read(cx).unavailable_screen();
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
                            .test_support()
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
    use super::{LibraryGate, UnavailableScreen};
    use desktop_app::library_session::LibraryOpen;
    use runtime::errors::SupervisorError;

    fn failed(error: SupervisorError) -> LibraryOpen {
        let mut open = LibraryOpen::default();
        open.begin_registration();
        open.registration_failed(error);
        open
    }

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
                LibraryGate::of(&failed(error.clone()), false, None),
                LibraryGate::Unavailable(screen),
                "{error}"
            );
        }
        assert_eq!(
            LibraryGate::of(&LibraryOpen::no_library(), false, None),
            LibraryGate::Unavailable(UnavailableScreen::CouldNotOpen)
        );
    }

    /// A failure that doesn't block the Library leaves the pages showing, with their banner.
    #[test]
    fn a_failure_that_does_not_block_shows_no_screen() {
        let open = failed(SupervisorError::CoordinatorUnavailable("busy".into()));
        assert_eq!(LibraryGate::of(&open, true, None), LibraryGate::Workspace);
    }

    #[test]
    fn an_open_holds_quiet_until_slow_and_a_retry_keeps_its_screen() {
        let mut open = LibraryOpen::default();
        assert_eq!(LibraryGate::of(&open, false, None), LibraryGate::Workspace);
        open.begin_registration();
        assert_eq!(
            LibraryGate::of(&open, false, None),
            LibraryGate::OpeningQuiet
        );
        assert_eq!(
            LibraryGate::of(&open, true, None),
            LibraryGate::Unavailable(UnavailableScreen::Opening)
        );
        assert_eq!(
            LibraryGate::of(&open, true, Some(UnavailableScreen::InUse)),
            LibraryGate::Unavailable(UnavailableScreen::InUse)
        );
        open.attached();
        assert_eq!(
            LibraryGate::of(&open, true, Some(UnavailableScreen::InUse)),
            LibraryGate::Workspace
        );
    }
}
