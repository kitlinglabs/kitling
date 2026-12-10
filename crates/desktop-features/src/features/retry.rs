//! Retry builders shared across routes whose initial read or refresh failed.

use crate::routes::paged_query_collection::{LOAD_FAILED_DESCRIPTION, TRY_AGAIN};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use gpui::{App, ClickEvent, ElementId, SharedString, Window};
use gpui_component::Sizable as _;
/// A route or pane whose first read failed: an [`ErrorState`] with [`LOAD_FAILED_DESCRIPTION`]
/// and a neutral [`TRY_AGAIN`] action.
pub(crate) fn load_failed(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    retry_id: impl Into<ElementId>,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> ErrorState {
    ErrorState::new(id, title, LOAD_FAILED_DESCRIPTION).action(
        app_button(retry_id, ButtonRole::Neutral)
            .label(TRY_AGAIN)
            .on_click(on_retry),
    )
}

/// A refresh that failed beside content that is already shown: a [`RefreshStatus::failed`] line
/// with a quiet [`TRY_AGAIN`] action.
pub(crate) fn refresh_failed(
    id: impl Into<ElementId>,
    message: impl Into<SharedString>,
    retry_id: impl Into<ElementId>,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> RefreshStatus {
    RefreshStatus::failed(
        id,
        message,
        app_button(retry_id, ButtonRole::Neutral)
            .xsmall()
            .label(TRY_AGAIN)
            .on_click(on_retry),
    )
}
