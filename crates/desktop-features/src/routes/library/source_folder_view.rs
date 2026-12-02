//! The Change source folder sheet's body (design spec S4c): a skeleton list while the folders
//! load, up to five folders in a gpui-component `List` (nothing preselected; the arrow keys
//! move, Return uses the selected one), "No other folders", or "Couldn't list folders" with
//! Retry; and Cancel and Use folder (↩). The list takes focus when it
//! arrives.

use super::library_session_controller::LibrarySessionController;
use super::source_folder::{
    COULDNT_LIST, FolderPhase, NO_OTHER_FOLDERS, SourceFolderSheet, USE_FOLDER, folder_label,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::muted_line;
use domain::upstream::UpstreamPath;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, Render, Role, SharedString, Subscription, Task,
    WeakEntity, Window, div, prelude::*, px,
};
use gpui_component::{
    Disableable as _, IndexPath, h_flex,
    list::{List, ListDelegate, ListItem, ListState},
    skeleton::Skeleton,
    v_flex,
};

/// One folder row's height, for the list's fixed height (a `List` measures equal rows).
const ROW_HEIGHT: f32 = 32.;

/// The folders as the `List` shows them; selecting one chooses it in the sheet, and Return (or
/// a click's confirm) checks it.
pub(crate) struct FolderList {
    folders: Vec<Option<UpstreamPath>>,
    selected: Option<usize>,
    sheet: WeakEntity<SourceFolderSheet>,
    controller: WeakEntity<LibrarySessionController>,
}

impl ListDelegate for FolderList {
    type Item = ListItem;

    fn perform_search(
        &mut self,
        _: &str,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        Task::ready(())
    }

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.folders.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let folder = self.folders.get(ix.row)?;
        let label: SharedString = folder_label(folder.as_ref()).into();
        Some(
            ListItem::new(("source-folder", ix.row))
                .selected(self.selected == Some(ix.row))
                .child(div().text_sm().truncate().child(label)),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix.map(|ix| ix.row);
        if let Some(index) = self.selected {
            let _ = self.sheet.update(cx, |sheet, cx| sheet.select(index, cx));
        }
        cx.notify();
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        // After this update: checking closes the sheet, and this list with it.
        let controller = self.controller.clone();
        window.defer(cx, move |window, cx| {
            let _ = controller.update(cx, |controller, cx| {
                controller.use_source_folder(window, cx);
            });
        });
    }
}

pub(crate) struct SourceFolderView {
    sheet: Entity<SourceFolderSheet>,
    controller: WeakEntity<LibrarySessionController>,
    focus: FocusHandle,
    /// The folders once they arrive.
    list: Option<Entity<ListState<FolderList>>>,
    _observe: Subscription,
}

impl SourceFolderView {
    pub(crate) fn new(
        sheet: Entity<SourceFolderSheet>,
        controller: WeakEntity<LibrarySessionController>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe_in(&sheet, window, |view, _, window, cx| {
            view.sync_list(window, cx);
            cx.notify();
        });
        // Once the sheet holding this view is open, so the list's focus is not taken back.
        cx.defer_in(window, Self::sync_list);
        Self {
            sheet,
            controller,
            focus: cx.focus_handle(),
            list: None,
            _observe: observe,
        }
    }

    /// Makes (and focuses) the list the first time the folders show; a retry, which lists them
    /// again, drops it.
    fn sync_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folders = match self.sheet.read(cx).phase() {
            FolderPhase::Ready(folders) if !folders.is_empty() => folders,
            FolderPhase::Ready(_) => return,
            FolderPhase::Closed | FolderPhase::Loading | FolderPhase::Failed => {
                self.list = None;
                return;
            }
        };
        if self.list.is_some() {
            return;
        }
        let delegate = FolderList {
            folders,
            selected: None,
            sheet: self.sheet.downgrade(),
            controller: self.controller.clone(),
        };
        let list = cx.new(|cx| ListState::new(delegate, window, cx));
        list.update(cx, |list, cx| list.focus(window, cx));
        self.list = Some(list);
    }
}

impl Focusable for SourceFolderView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SourceFolderView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sheet = self.sheet.read(cx);
        let phase = sheet.phase();
        let body = match &phase {
            FolderPhase::Closed => div().into_any_element(),
            FolderPhase::Loading => v_flex()
                .id("source-folder-loading")
                .role(Role::Status)
                .aria_label("Loading folders")
                .gap(px(8.))
                .children((0..3).map(|_| Skeleton::new().h(px(28.))))
                .into_any_element(),
            FolderPhase::Failed => {
                let controller = self.controller.clone();
                h_flex()
                    .id("source-folder-failed")
                    .role(Role::Status)
                    .aria_label(COULDNT_LIST)
                    .gap(px(8.))
                    .child(muted_line("source-folder-failed-text", COULDNT_LIST, cx))
                    .child(
                        app_button("source-folder-retry", ButtonRole::Neutral)
                            .label(super::install_sheet_presenters::RETRY)
                            .on_click(move |_, _, cx| {
                                let _ = controller.update(cx, |controller, cx| {
                                    controller.retry_source_folders(cx);
                                });
                            }),
                    )
                    .into_any_element()
            }
            FolderPhase::Ready(folders) if folders.is_empty() => {
                muted_line("source-folder-none", NO_OTHER_FOLDERS, cx).into_any_element()
            }
            FolderPhase::Ready(folders) => {
                let rows = folders.len();
                div()
                    .id("source-folders")
                    .role(Role::Group)
                    .aria_label("Folders")
                    .w_full()
                    .h(px(
                        ROW_HEIGHT * f32::from(u16::try_from(rows).unwrap_or(u16::MAX))
                    ))
                    .children(
                        self.list
                            .as_ref()
                            .map(|list| List::new(list).scrollbar_visible(false)),
                    )
                    .into_any_element()
            }
        };
        v_flex()
            .id("source-folder")
            .track_focus(&self.focus)
            .gap(px(16.))
            .child(body)
    }
}

/// The sheet's footer, Cancel and Use folder, which stays in view while the body scrolls.
pub(crate) struct SourceFolderFooter {
    sheet: Entity<SourceFolderSheet>,
    controller: WeakEntity<LibrarySessionController>,
    _observe: Subscription,
}

impl SourceFolderFooter {
    pub(crate) fn new(
        sheet: Entity<SourceFolderSheet>,
        controller: WeakEntity<LibrarySessionController>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&sheet, |_, _, cx| cx.notify());
        Self {
            sheet,
            controller,
            _observe: observe,
        }
    }
}

impl Render for SourceFolderFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.sheet.read(cx).selected();
        let controller = self.controller.clone();
        let cancel = self.controller.clone();
        h_flex()
            .justify_end()
            .gap(px(8.))
            .child(
                app_button("source-folder-cancel", ButtonRole::Neutral)
                    .label("Cancel")
                    .on_click(move |_, window, cx| {
                        let _ = cancel.update(cx, |controller, cx| {
                            controller.cancel_source_folder(window, cx);
                        });
                    }),
            )
            .child(
                app_button("source-folder-check", ButtonRole::Primary)
                    .label(USE_FOLDER)
                    .disabled(selected.is_none())
                    .on_click(move |_, window, cx| {
                        let _ = controller.update(cx, |controller, cx| {
                            controller.use_source_folder(window, cx);
                        });
                    }),
            )
    }
}
