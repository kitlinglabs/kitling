//! What a route's flow reads from the window's Library session: the open Library, its data
//! folder, and the window's sheets. A flow holds a [`LibraryLink`] instead of the session, so it
//! owns its own state and never reaches into the session's.

use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::library::sheet_dialogs::{Sheet, SheetDialogs};
use engine::ids::LibraryId;
use gpui::{App, Entity, WeakEntity};

/// A flow's view of the window's Library session, read when the flow acts. A flow never acts
/// while the session itself is being updated: the session hands work to a flow, it doesn't call
/// into one.
#[derive(Clone)]
pub(crate) struct LibraryLink {
    session: WeakEntity<LibrarySessionController>,
    sheet_dialogs: Entity<SheetDialogs>,
}

impl LibraryLink {
    pub(crate) const fn new(
        session: WeakEntity<LibrarySessionController>,
        sheet_dialogs: Entity<SheetDialogs>,
    ) -> Self {
        Self {
            session,
            sheet_dialogs,
        }
    }

    fn read<R>(&self, cx: &App, read: impl FnOnce(&LibrarySessionController) -> R) -> Option<R> {
        self.session.upgrade().map(|session| read(session.read(cx)))
    }

    /// The open Library; `None` while none is open.
    pub(crate) fn library_id(&self, cx: &App) -> Option<LibraryId> {
        self.read(cx, LibrarySessionController::library_id)
            .flatten()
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
