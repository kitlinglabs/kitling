use crate::navigation::Route;
use crate::resource_edit_session::ResourceEditSnapshot;
use crate::workspace_selection::WorkspaceSelection;
use domain::identifiers::ResourceId;
use domain::identifiers::RevisionId;
use engine::read_models::ResourceDetail;
use std::sync::Arc;

/// Window-local application state for the Resource detail inspector.
///
/// Presentation state such as the Markdown entity is kept by the presentation seam, and the
/// selected identity by the Resources route's selection, which passes it in. This session only
/// owns request admission, the route, and the verified detail payload.
pub struct ResourceInspectorSession {
    request_route: Route,
    workspace_selection: WorkspaceSelection,
    /// Shared with the query store that delivered it.
    detail: Option<Arc<ResourceDetail>>,
    /// The previous selection's detail, kept on screen as a stand-in while the next one is read
    /// so the pane does not flash empty between them. It is never `detail`: nothing acts on it,
    /// and it goes once the next detail answers, its read fails, or the read is slow.
    outgoing: Option<Arc<ResourceDetail>>,
    loading: bool,
    /// The read in flight has run past the loading delay, so the pane says it is loading.
    loading_slow: bool,
    error: Option<String>,
}

impl ResourceInspectorSession {
    #[must_use]
    pub const fn new(route: Route) -> Self {
        Self {
            request_route: route,
            workspace_selection: WorkspaceSelection::GlobalVault,
            detail: None,
            outgoing: None,
            loading: false,
            loading_slow: false,
            error: None,
        }
    }

    pub fn set_workspace_selection(&mut self, selection: WorkspaceSelection) -> bool {
        if self.workspace_selection == selection {
            return false;
        }
        self.workspace_selection = selection;
        self.invalidate_request();
        true
    }

    #[must_use]
    pub const fn loading(&self) -> bool {
        self.loading
    }

    #[must_use]
    pub const fn refreshing(&self) -> bool {
        self.loading && self.detail.is_some()
    }

    /// Whether the read in flight has run past the loading delay.
    #[must_use]
    pub const fn loading_slow(&self) -> bool {
        self.loading && self.loading_slow
    }

    /// The previous selection's detail, shown only as a stand-in until the next one is read.
    #[must_use]
    pub const fn outgoing(&self) -> Option<&Arc<ResourceDetail>> {
        self.outgoing.as_ref()
    }

    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[must_use]
    pub fn detail(&self) -> Option<&ResourceDetail> {
        self.detail.as_deref()
    }

    /// The shared detail, for presentation that keeps it without copying.
    #[must_use]
    pub const fn shared_detail(&self) -> Option<&Arc<ResourceDetail>> {
        self.detail.as_ref()
    }

    pub fn normalize_route(&mut self, route: Route) {
        let route_changed = route != self.request_route;
        self.request_route = route;
        if route_changed {
            self.invalidate_request();
        }
    }

    /// Starts a detail request for `selected_id` and returns the validated identity to send to
    /// the supervisor.
    ///
    /// A loaded detail remains available while it is revalidated. Selection, route, and Library
    /// changes clear the detail before reaching this method, so retaining it here cannot display a
    /// different Resource under the new identity.
    pub fn begin_request(&mut self, route: Route, selected_id: Option<&str>) -> Option<ResourceId> {
        self.request_route = route;
        self.loading = true;
        self.loading_slow = false;
        self.error = None;
        let Some(selected_id) = selected_id else {
            self.loading = false;
            return None;
        };
        if let Ok(resource_id) = ResourceId::try_new(selected_id.to_owned()) {
            Some(resource_id)
        } else {
            self.loading = false;
            self.outgoing = None;
            self.error = Some("This Library item has an invalid identity".into());
            None
        }
    }

    /// Whether a result for `resource_id` answers the request in flight for `selected_id`.
    #[must_use]
    pub fn accepts_result(
        &self,
        resource_id: &str,
        route: Route,
        selected_id: Option<&str>,
    ) -> bool {
        self.loading && self.request_route == route && selected_id == Some(resource_id)
    }

    /// Replaces the verified payload after the caller has admitted its identity.
    pub fn replace_detail(&mut self, detail: impl Into<Arc<ResourceDetail>>) {
        self.detail = Some(detail.into());
        self.outgoing = None;
        self.loading = false;
        self.error = None;
    }

    /// Applies a committed edit to the verified detail already shown in the inspector.
    ///
    /// Save completion must not clear the detail and start a second read. That would briefly
    /// replace a stable editor with the loading state, and it would also risk resetting focus and
    /// undo state in the presentation entity. The canonical save has already returned the new
    /// head identity, so update only the Resource payload in place.
    pub fn replace_committed_resource(
        &mut self,
        resource_id: &str,
        snapshot: &ResourceEditSnapshot,
        bundle_digest: &str,
        updated_at: &str,
        head_revision_id: RevisionId,
    ) -> bool {
        let Ok(bundle_digest) = domain::identifiers::BundleDigest::try_new(bundle_digest) else {
            return false;
        };
        let Some(detail) = self.detail.as_mut() else {
            return false;
        };
        if detail.resource.id != resource_id {
            return false;
        }

        let mut resource = detail.resource.clone();
        if resource
            .update_metadata(
                snapshot.name().to_owned(),
                resource.slug.to_string(),
                snapshot.description().to_owned(),
                snapshot.tags().to_vec(),
            )
            .is_err()
        {
            return false;
        }
        if resource
            .update_invocation_policy(snapshot.invocation_policy())
            .is_err()
        {
            return false;
        }
        let Ok(transition) = resource.replace_bundle(
            resource.format,
            resource.entrypoint_path.clone(),
            snapshot.content().to_owned(),
            bundle_digest,
            resource.files.clone(),
            updated_at.to_owned(),
        ) else {
            return false;
        };
        let (resource, _) = transition.into_parts();
        // Copies the payload only while the query store still shares it.
        let detail = Arc::make_mut(detail);
        detail.resource = resource;
        detail.head_revision_id = head_revision_id;
        self.loading = false;
        self.error = None;
        true
    }

    /// The read failed: the error shows at once, in place of any stand-in.
    pub fn finish_error(&mut self, message: String) {
        self.loading = false;
        self.outgoing = None;
        self.error = Some(message);
    }

    /// Drops the detail and any request in flight: the selection, route, or Library changed.
    pub fn clear_detail(&mut self) {
        self.invalidate_request();
    }

    /// The selection moved to another Resource: like [`Self::clear_detail`], but the detail
    /// being left stays as the outgoing stand-in. Leaving one that never answered keeps the
    /// stand-in it already had.
    pub fn move_to_next(&mut self) {
        let outgoing = self.detail.take().or_else(|| self.outgoing.take());
        self.invalidate_request();
        self.outgoing = outgoing;
    }

    /// The loading delay ran out: the stand-in goes, and a read still in flight says it is
    /// loading.
    pub fn loading_delay_elapsed(&mut self) {
        self.outgoing = None;
        self.loading_slow = self.loading;
    }

    fn invalidate_request(&mut self) {
        self.detail = None;
        self.outgoing = None;
        self.loading = false;
        self.loading_slow = false;
        self.error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_and_workspace_change_reject_pending_details() {
        let mut session = ResourceInspectorSession::new(Route::Resources);
        session.begin_request(Route::Resources, Some("one"));
        session.set_workspace_selection(WorkspaceSelection::Project("project".into()));
        assert!(!session.accepts_result("one", Route::Resources, Some("one")));
        assert!(!session.loading());
        session.begin_request(Route::Resources, Some("one"));
        // Closing the inspector clears the selection and the detail.
        session.clear_detail();
        assert!(!session.loading());
        assert!(!session.accepts_result("one", Route::Resources, Some("one")));
        assert!(!session.accepts_result("one", Route::Resources, None));
    }

    #[test]
    fn selection_reset_invalidates_stale_detail() {
        let mut session = ResourceInspectorSession::new(Route::Resources);
        session.begin_request(Route::Resources, Some("one"));
        // A new selection clears the request in flight.
        session.clear_detail();
        assert!(!session.accepts_result("one", Route::Resources, Some("two")));
        session.begin_request(Route::Resources, Some("two"));
        assert!(!session.accepts_result("one", Route::Resources, Some("two")));
    }

    /// Moving to another Resource keeps the one being left only as a stand-in: the new
    /// selection has no detail, and the stand-in goes once the next detail answers or fails, or
    /// the loading delay runs out.
    #[test]
    fn moving_on_keeps_the_outgoing_detail_as_a_stand_in() {
        let detail = |id: &str| {
            crate::resource_test_support::test_resource_detail(id, "revision-1", "# Body")
        };
        let mut session = ResourceInspectorSession::new(Route::Resources);
        session.replace_detail(detail("one"));
        session.move_to_next();
        session.begin_request(Route::Resources, Some("two"));
        assert!(session.detail().is_none(), "the stand-in is not the detail");
        assert_eq!(
            session.outgoing().map(|d| d.resource.id.as_str()),
            Some("one")
        );

        // Leaving a Resource that never answered keeps the stand-in already shown.
        session.move_to_next();
        session.begin_request(Route::Resources, Some("three"));
        assert_eq!(
            session.outgoing().map(|d| d.resource.id.as_str()),
            Some("one")
        );
        session.replace_detail(detail("three"));
        assert!(session.outgoing().is_none(), "the next detail replaces it");

        session.move_to_next();
        session.begin_request(Route::Resources, Some("four"));
        session.finish_error("failed".into());
        assert!(session.outgoing().is_none(), "an error shows at once");

        session.replace_detail(detail("four"));
        session.move_to_next();
        session.begin_request(Route::Resources, Some("five"));
        assert!(!session.loading_slow());
        session.loading_delay_elapsed();
        assert!(session.outgoing().is_none(), "the delay drops it");
        assert!(session.loading_slow(), "and the read says it is loading");

        session.replace_detail(detail("five"));
        session.move_to_next();
        session.clear_detail();
        assert!(session.outgoing().is_none(), "closing drops it");
    }

    #[test]
    fn route_change_invalidates_pending_detail() {
        let mut session = ResourceInspectorSession::new(Route::Resources);
        session.begin_request(Route::Resources, Some("one"));
        session.normalize_route(Route::Settings);
        assert!(!session.accepts_result("one", Route::Resources, Some("one")));
    }

    #[test]
    fn committed_resource_update_preserves_loaded_detail_without_loading() {
        use domain::resource::InvocationPolicy;

        let mut session = ResourceInspectorSession::new(Route::Resources);
        session.replace_detail(crate::resource_test_support::test_resource_detail(
            "resource-1",
            "revision-1",
            "Review changes",
        ));

        let request = session
            .begin_request(Route::Resources, Some("resource-1"))
            .unwrap_or_else(|| panic!("selected resource should be requestable"));
        assert_eq!(request.as_str(), "resource-1");
        assert!(session.refreshing());
        assert!(session.detail().is_some());
        session.finish_error("refresh failed".into());
        assert!(!session.refreshing());
        assert!(session.detail().is_some());
        assert_eq!(session.error(), Some("refresh failed"));

        let snapshot = ResourceEditSnapshot::new(
            "Review updated",
            "Updated description",
            vec!["quality".into(), "edited".into()],
            "Updated content",
        )
        .with_invocation_policy(InvocationPolicy {
            allow_model_invocation: true,
            ..InvocationPolicy::default()
        });
        assert!(session.replace_committed_resource(
            "resource-1",
            &snapshot,
            "bundle-2",
            "2026-08-08T00:01:00.000Z",
            crate::test_id::<domain::identifiers::RevisionId>("revision-2"),
        ));
        assert!(!session.loading());
        let Some(detail) = session.detail() else {
            panic!("detail remains loaded");
        };
        assert_eq!(detail.resource.name, "Review updated");
        assert_eq!(detail.resource.entrypoint_content, "Updated content");
        assert!(detail.resource.invocation_policy.allow_model_invocation);
        assert_eq!(detail.resource.bundle_digest, "bundle-2");
        assert_eq!(
            detail.head_revision_id,
            crate::test_id::<domain::identifiers::RevisionId>("revision-2")
        );
    }
}
