//! What a route's flow reads from the window's Library session: the open Library and the
//! window's sheets. A flow holds a [`LibraryLink`] instead of the session, so it
//! owns its own state and never reaches into the session's.

use crate::routes::library::sheet_dialogs::{Sheet, SheetDialogs};
use desktop_app::library_session::LibrarySession;
use engine::ids::LibraryId;
use gpui::{App, Entity};

/// A flow's view of the window's Library session, read when the flow acts.
#[derive(Clone)]
pub(crate) struct LibraryLink {
    session: Entity<LibrarySession>,
    sheet_dialogs: Entity<SheetDialogs>,
}

impl LibraryLink {
    pub(crate) const fn new(
        session: Entity<LibrarySession>,
        sheet_dialogs: Entity<SheetDialogs>,
    ) -> Self {
        Self {
            session,
            sheet_dialogs,
        }
    }

    /// The open Library; `None` while none is open.
    pub(crate) fn library_id(&self, cx: &App) -> Option<LibraryId> {
        self.session
            .read(cx)
            .subscription()
            .map(|subscription| subscription.library_id().clone())
    }

    pub(crate) const fn sheet_dialogs(&self) -> &Entity<SheetDialogs> {
        &self.sheet_dialogs
    }

    /// Whether any sheet is open in the window: a second one never opens over it.
    pub(crate) fn sheet_open(&self, cx: &App) -> bool {
        self.sheet_dialogs.read(cx).any_open()
    }

    pub(crate) fn close_sheet(&self, sheet: Sheet, cx: &mut App) {
        if let Some(handle) = self
            .sheet_dialogs
            .update(cx, |dialogs, _| dialogs.take(sheet))
        {
            handle.close(cx);
        }
    }
}
