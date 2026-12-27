//! Translates native filesystem events into the application's [`WatchInvalidation`]s.

use desktop_app::library_watch::{LibraryWatchChange, RootedRequest, WatchInvalidation};
use engine::{
    library_runtime::SourceRefreshRequest,
    usage::{ActivityScanRequest, UsageChangedPath, UsageSourceChange, UsageSourceKey},
};
use harnesses::filesystem::is_staged_by_delivery;
use notify::{Event, EventKind};
use std::path::{Path, PathBuf};

pub fn for_library_root(root: &Path, event: &Event) -> Option<WatchInvalidation> {
    if event.need_rescan() {
        return Some(WatchInvalidation {
            library: Some(LibraryWatchChange {
                resource_ids: None,
                root_changed: true,
                rescan: true,
            }),
            ..WatchInvalidation::default()
        });
    }
    if !supported_event(event) {
        return None;
    }
    let root_changed = event
        .paths
        .iter()
        .any(|path| path == root || path == &root.join("resources"));
    let refresh = root_changed
        || event
            .paths
            .iter()
            .any(|path| is_library_refresh_path(root, path));
    refresh.then_some(WatchInvalidation {
        library: Some(LibraryWatchChange {
            resource_ids: (!root_changed)
                .then(|| {
                    event
                        .paths
                        .iter()
                        .filter_map(|path| canonical_resource_id(root, path))
                        .collect::<Vec<_>>()
                })
                .filter(|ids| !ids.is_empty() && ids.len() <= 256),
            root_changed,
            rescan: false,
        }),
        ..WatchInvalidation::default()
    })
}

/// `still_watched` tells whether the watch on `root` outlives whatever replaced the root itself. It
/// may read the filesystem, so it is asked only then.
pub fn for_source_root(
    root: &Path,
    event: &Event,
    still_watched: impl Fn() -> bool,
) -> Option<WatchInvalidation> {
    if event.need_rescan() {
        return Some(WatchInvalidation {
            sources: Some(RootedRequest::sources_root_changed()),
            ..WatchInvalidation::default()
        });
    }
    if !supported_event(event) {
        return None;
    }
    let at_or_above_root = event.paths.iter().any(|path| root.starts_with(path));
    // What a delivery stages beside a copy is never a source. Counting it would also hide that
    // the rest of the batch is only that delivery's echo.
    let mut under_root = event
        .paths
        .iter()
        .filter(|path| path.starts_with(root) && !is_staged_by_delivery(root, path))
        .peekable();
    if !at_or_above_root && under_root.peek().is_none() {
        return None;
    }
    // A content or metadata edit of a file root itself is an ordinary change under the root, and
    // so is saving it by writing a new file over it.
    let root_changed = replaces_root(event)
        && at_or_above_root
        && !(only_at_or_under(root, event) && still_watched());
    let sources = if root_changed {
        RootedRequest::sources_root_changed()
    } else {
        // Edits, creations, removals, and renames name the entries that changed, so the scan
        // and the own-write echo check can stay with them; any other kind hints the whole root.
        let changed_paths = matches!(
            event.kind,
            EventKind::Modify(
                notify::event::ModifyKind::Data(_) | notify::event::ModifyKind::Name(_)
            ) | EventKind::Create(_)
                | EventKind::Remove(_)
        )
        .then(|| under_root.take(257).cloned().collect::<Vec<_>>())
        .unwrap_or_default();
        RootedRequest {
            root_changed: false,
            request: SourceRefreshRequest::paths([root.to_path_buf()], changed_paths),
        }
    };
    Some(WatchInvalidation {
        sources: Some(sources),
        ..WatchInvalidation::default()
    })
}

/// Never scans sources. The root or an ancestor being created, removed, or renamed re-arms the
/// watches unless the root is `still_watched` ([`for_source_root`]).
pub fn for_plugin_root(
    root: &Path,
    event: &Event,
    still_watched: impl Fn() -> bool,
) -> Option<WatchInvalidation> {
    if !event.need_rescan() && !supported_event(event) {
        return None;
    }
    let changed = event.need_rescan()
        || event
            .paths
            .iter()
            .any(|path| path.starts_with(root) || root.starts_with(path));
    let root_changed = event.need_rescan()
        || (replaces_root(event)
            && event.paths.iter().any(|path| root.starts_with(path))
            && !(only_at_or_under(root, event) && still_watched()));
    changed.then_some(WatchInvalidation {
        plugins: true,
        plugin_root_changed: root_changed,
        ..WatchInvalidation::default()
    })
}

pub fn for_harness_configuration_root(root: &Path, event: &Event) -> Option<WatchInvalidation> {
    if !event.need_rescan() && !supported_event(event) {
        return None;
    }
    let configuration_changed = event.need_rescan()
        || event
            .paths
            .iter()
            .any(|path| path == root || root.starts_with(path));
    configuration_changed.then_some(WatchInvalidation {
        library: Some(LibraryWatchChange {
            resource_ids: None,
            root_changed: false,
            rescan: event.need_rescan(),
        }),
        harness_detection_changed: true,
        ..WatchInvalidation::default()
    })
}

pub fn for_activity_root(root: &ActivityWatchRoot, event: &Event) -> Option<WatchInvalidation> {
    if !event.need_rescan() && !supported_event(event) {
        return None;
    }
    let root_changed = event.paths.iter().any(|path| path == &root.path);
    let evidence_changed = event
        .paths
        .iter()
        .any(|path| path == &root.path || path.starts_with(&root.path));
    if !event.need_rescan() && !evidence_changed {
        return None;
    }
    let relative_paths = event
        .paths
        .iter()
        .filter_map(|path| path.strip_prefix(&root.path).ok())
        .filter(|path| !path.as_os_str().is_empty())
        .filter_map(|path| UsageChangedPath::try_new(path.to_path_buf()).ok())
        .collect::<Vec<_>>();
    // An event touching more paths than one request may carry invalidates the whole source.
    let dirty_sources = UsageSourceChange::new(root.source.clone(), relative_paths)
        .or_else(|_| UsageSourceChange::new(root.source.clone(), []))
        .map_or_default(|change| vec![change]);
    Some(WatchInvalidation {
        activity: Some(RootedRequest {
            root_changed,
            request: if event.need_rescan() {
                ActivityScanRequest::full_scan()
            } else {
                ActivityScanRequest::dirty_sources(dirty_sources)
            },
        }),
        ..WatchInvalidation::default()
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityWatchRoot {
    pub source: UsageSourceKey,
    pub path: PathBuf,
}

/// Whether nothing above `root` is named: what happens to an ancestor can take the root with it.
fn only_at_or_under(root: &Path, event: &Event) -> bool {
    !event
        .paths
        .iter()
        .any(|path| path != root && root.starts_with(path))
}

const fn replaces_root(event: &Event) -> bool {
    matches!(
        event.kind,
        EventKind::Any
            | EventKind::Other
            | EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(notify::event::ModifyKind::Name(_))
    )
}

const fn supported_event(event: &Event) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    matches!(
        event.kind,
        EventKind::Any
            | EventKind::Create(_)
            | EventKind::Modify(_)
            | EventKind::Remove(_)
            | EventKind::Other
    )
}

fn is_library_refresh_path(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut components = relative.components();
    matches!(components.next(), Some(component) if component.as_os_str() == "resources")
        && components.next().is_some()
        && components
            .next()
            .is_none_or(|component| component.as_os_str() == "canonical")
}

fn canonical_resource_id(root: &Path, path: &Path) -> Option<domain::identifiers::ResourceId> {
    let mut components = path.strip_prefix(root).ok()?.components();
    if components.next()?.as_os_str() != "resources" {
        return None;
    }
    let id = components.next()?.as_os_str().to_str()?;
    if components
        .next()
        .is_some_and(|component| component.as_os_str() != "canonical")
    {
        return None;
    }
    domain::identifiers::ResourceId::try_new(id).ok()
}
