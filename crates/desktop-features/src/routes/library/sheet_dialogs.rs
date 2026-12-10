//! Which Library sheets have a native macOS sheet open, recorded by their [`NativeSheetHandle`].
//! Sheets close by identity (`NativeSheetHandle::close`), so another sheet opened on top stays.

use crate::shell::native_sheet::NativeSheetHandle;
use gpui::AnyWindowHandle;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::native_sheet::{NativeSheetSpec, open_native_sheet};
    use gpui::{
        AppContext as _, Context, IntoElement, Render, TestAppContext, Window, div, px, size,
    };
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
