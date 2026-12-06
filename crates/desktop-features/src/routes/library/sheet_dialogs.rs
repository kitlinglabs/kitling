//! Which Library sheets have a dialog open, as one value: each open sheet with its dialog's
//! focus handle, the dialog's identity in the window's stack. Sheets close by that identity
//! (`WindowExt::close_dialog_by_focus`), so a dialog over a sheet, the session's or not, stays.

use gpui::FocusHandle;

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

#[derive(Default)]
pub(crate) struct SheetDialogs {
    open: Vec<(Sheet, FocusHandle)>,
}

impl SheetDialogs {
    pub(crate) fn opened(&mut self, sheet: Sheet, dialog: FocusHandle) {
        self.open.push((sheet, dialog));
    }

    pub(crate) const fn any_open(&self) -> bool {
        !self.open.is_empty()
    }

    pub(crate) fn open_top_first(&self) -> Vec<Sheet> {
        self.open.iter().rev().map(|(sheet, _)| *sheet).collect()
    }

    #[cfg(test)]
    pub(crate) fn dialog(&self, sheet: Sheet) -> Option<&FocusHandle> {
        self.open
            .iter()
            .rev()
            .find(|(open, _)| *open == sheet)
            .map(|(_, dialog)| dialog)
    }

    pub(crate) fn take(&mut self, sheet: Sheet) -> Option<FocusHandle> {
        let index = self.open.iter().rposition(|(open, _)| *open == sheet)?;
        Some(self.open.remove(index).1)
    }

    pub(crate) fn forget(&mut self, dialog: &FocusHandle) {
        self.open.retain(|(_, open)| open != dialog);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    #[allow(clippy::needless_pass_by_ref_mut)]
    fn a_sheet_is_open_until_taken_or_forgotten(cx: &mut TestAppContext) {
        let (install, trust) = cx.update(|cx| (cx.focus_handle(), cx.focus_handle()));
        let mut dialogs = SheetDialogs::default();
        dialogs.opened(Sheet::Install, install.clone());
        dialogs.opened(Sheet::ProjectTrust, trust.clone());
        assert_eq!(
            dialogs.open_top_first(),
            vec![Sheet::ProjectTrust, Sheet::Install]
        );
        assert_eq!(dialogs.take(Sheet::Install), Some(install));
        assert_eq!(dialogs.take(Sheet::Install), None);
        assert_eq!(dialogs.dialog(Sheet::ProjectTrust), Some(&trust));
        dialogs.forget(&trust);
        assert!(!dialogs.any_open());
    }
}
