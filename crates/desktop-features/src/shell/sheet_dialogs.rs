//! Which Library sheets have a native macOS sheet open, recorded by their [`NativeSheetHandle`].
//! Sheets close by identity (`NativeSheetHandle::close`), so another sheet opened on top stays.

use crate::shell::native_sheet::NativeSheetHandle;
use gpui::{AnyWindowHandle, App, AppContext as _, Entity, Window};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Sheet {
    AddFromGit,
    Install,
    SourceFolder,
    ProjectTrust,
    PluginPicker,
    InstallQuestions,
    Share,
    Replace,
    Delete,
    QueueSummary,
    NumberedCopies,
}

impl Sheet {
    /// Preferred native sheet window size before clamping to the parent viewport.
    pub(crate) const fn default_size(self) -> gpui::Size<gpui::Pixels> {
        use gpui::{px, size};
        match self {
            Self::AddFromGit => size(px(480.), px(310.)),
            Self::Delete => size(px(480.), px(320.)),
            Self::NumberedCopies => size(px(480.), px(300.)),
            Self::SourceFolder => size(px(480.), px(420.)),
            Self::QueueSummary | Self::Install => size(px(480.), px(440.)),
            Self::PluginPicker => size(px(480.), px(500.)),
            Self::Share | Self::InstallQuestions => size(px(500.), px(620.)),
            Self::ProjectTrust => size(px(480.), px(340.)),
            Self::Replace => size(px(480.), px(260.)),
        }
    }
}

#[derive(Default)]
pub(crate) struct SheetDialogs {
    open: Vec<(Sheet, NativeSheetHandle)>,
}

impl SheetDialogs {
    pub(crate) fn opened(&mut self, sheet: Sheet, handle: NativeSheetHandle) {
        self.open.push((sheet, handle));
    }

    pub(crate) const fn any_open(&self) -> bool {
        !self.open.is_empty()
    }

    pub(crate) fn open_top_first(&self) -> Vec<Sheet> {
        self.open.iter().rev().map(|(sheet, _)| *sheet).collect()
    }

    pub(crate) fn dialog(&self, sheet: Sheet) -> Option<&NativeSheetHandle> {
        self.open
            .iter()
            .rev()
            .find(|(open, _)| *open == sheet)
            .map(|(_, handle)| handle)
    }

    pub(crate) fn take(&mut self, sheet: Sheet) -> Option<NativeSheetHandle> {
        let index = self.open.iter().rposition(|(open, _)| *open == sheet)?;
        Some(self.open.remove(index).1)
    }

    pub(crate) fn forget(&mut self, window: AnyWindowHandle) {
        self.open.retain(|(_, open)| open.window_handle() != window);
    }
}

/// A sheet's state: made the first time the sheet opens, then kept for the window's life.
pub(crate) struct LazySheet<T>(std::cell::OnceCell<Entity<T>>);

impl<T> Default for LazySheet<T> {
    fn default() -> Self {
        Self(std::cell::OnceCell::new())
    }
}

impl<T: Default + 'static> LazySheet<T> {
    /// The state, made now when the sheet has never opened.
    pub(crate) fn entity(&self, cx: &mut App) -> Entity<T> {
        self.0.get_or_init(|| cx.new(|_| T::default())).clone()
    }

    /// The state once the sheet has opened. An answer arriving after it updates this, so it
    /// never makes the state of a sheet that was not opened.
    pub(crate) fn existing(&self) -> Option<&Entity<T>> {
        self.0.get()
    }
}

const SHEET_MIN_WIDTH: f32 = 400.;
const SHEET_MIN_HEIGHT: f32 = 280.;

/// Opens `sheet` as a native macOS modal sheet recorded in `dialogs`, which closes it by
/// identity. `content` finishes the sheet inside its own window, as
/// [`open_native_sheet_with`](crate::shell::native_sheet::open_native_sheet_with)'s does: it
/// gets `sheet`'s spec (its preferred size, resizable, a scrolling body under `title`, the record
/// forgotten once the window closes) and adds the body, footer, focus, and the Return and Escape
/// handlers, each of which says whether the sheet may close.
///
/// Returns what `content` kept. When the sheet cannot open, the error is logged and returned: the
/// caller leaves its state as it was.
pub(crate) fn open_sheet_dialog<T>(
    dialogs: &Entity<SheetDialogs>,
    sheet: Sheet,
    title: impl Fn(&App) -> gpui::SharedString + 'static,
    window: &Window,
    cx: &mut App,
    content: impl FnOnce(
        crate::shell::native_sheet::NativeSheetSpec,
        &mut Window,
        &mut App,
    ) -> (crate::shell::native_sheet::NativeSheetSpec, T),
) -> anyhow::Result<T> {
    use crate::shell::native_sheet::{NativeSheetSpec, open_native_sheet_with};
    use gpui::{px, size};

    let forget = dialogs.clone();
    let spec = NativeSheetSpec::without_body(title, sheet.default_size())
        .min_size(size(px(SHEET_MIN_WIDTH), px(SHEET_MIN_HEIGHT)))
        .resizable(true)
        .scrollable_body(true)
        .on_close(move |closed, cx| forget.update(cx, |dialogs, _| dialogs.forget(closed)));
    match open_native_sheet_with(window, cx, spec, content) {
        Ok((handle, kept)) => {
            dialogs.update(cx, |dialogs, _| dialogs.opened(sheet, handle));
            Ok(kept)
        }
        Err(error) => {
            tracing::warn!(?sheet, error = %error, "failed to open native sheet");
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::native_sheet::{NativeSheetSpec, open_native_sheet};
    use gpui::{Context, IntoElement, Render, TestAppContext, Window, div, px, size};
    use gpui_component::Root;

    struct Dummy;
    impl Render for Dummy {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn a_sheet_is_open_until_taken_or_forgotten(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let parent = cx.add_window(|window, cx| {
            let view = cx.new(|_| Dummy);
            Root::new(view, window, cx)
        });
        let (install, trust) = parent
            .update(cx, |_, window, cx| {
                let install = open_native_sheet(
                    window,
                    cx,
                    NativeSheetSpec::new("Install", size(px(400.), px(300.)), |_, _| {
                        div().into_any_element()
                    }),
                )
                .unwrap_or_else(|error| panic!("open install: {error}"));
                let trust = open_native_sheet(
                    window,
                    cx,
                    NativeSheetSpec::new("Trust", size(px(400.), px(300.)), |_, _| {
                        div().into_any_element()
                    }),
                )
                .unwrap_or_else(|error| panic!("open trust: {error}"));
                (install, trust)
            })
            .unwrap_or_else(|error| panic!("update parent: {error}"));
        let mut dialogs = SheetDialogs::default();
        dialogs.opened(Sheet::Install, install.clone());
        dialogs.opened(Sheet::ProjectTrust, trust.clone());
        assert_eq!(
            dialogs.open_top_first(),
            vec![Sheet::ProjectTrust, Sheet::Install]
        );
        let taken = dialogs
            .take(Sheet::Install)
            .unwrap_or_else(|| panic!("install handle"));
        assert_eq!(taken.window_handle(), install.window_handle());
        assert!(dialogs.take(Sheet::Install).is_none());
        assert!(dialogs.dialog(Sheet::ProjectTrust).is_some());
        dialogs.forget(trust.window_handle());
        assert!(!dialogs.any_open());
    }
}
