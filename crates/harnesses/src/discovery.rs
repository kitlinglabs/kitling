//! Read-only discovery of supported native harness resources.

// Child modules expose crate-internal helpers as `pub(crate)` so sibling Modules import them
// from their owning file; the nursery lint misreads those as redundant.
#![allow(clippy::redundant_pub_crate)]

use std::{
    collections::{BTreeSet, HashMap},
    ops::Bound,
    path::{Path, PathBuf},
    sync::Arc,
};

use chrono::{SecondsFormat, Utc};
use domain::{
    discovery::{
        DiscoveredResource, DiscoveryCandidate, DiscoveryDiagnostic, DiscoveryDiagnosticKind,
        DiscoveryLocation, DiscoveryReport, DiscoveryScan,
    },
    harness::HarnessId,
    library::Project,
    resource::{RepresentationFormat, Scope, SourceOwnership},
};

#[cfg(test)]
use crate::bundle_entries::BundleLimits;
use crate::inventory::{HarnessEnvironment, supported_harnesses};
use crate::spec::{policy::shared::DiscoveryLayout, spec};
use crate::{error::Result, fingerprint::sha256};

pub(crate) mod bundle;
pub mod candidate_metadata;
pub(crate) mod candidates;
pub(crate) mod scan;

use candidates::coalesce_shared_candidates;
use scan::{scan_project_harness, scan_user_harness};

/// Invalidated paths, kept sorted so each lookup is logarithmic instead of a scan of every path.
#[derive(Default)]
struct DirtyPaths(BTreeSet<PathBuf>);

impl DirtyPaths {
    /// Records each hint under its given spelling and, when it resolves, its canonical path.
    fn new(hints: &[PathBuf]) -> Self {
        Self(
            hints
                .iter()
                .flat_map(|path| std::iter::once(path.clone()).chain(path.canonicalize().ok()))
                .collect(),
        )
    }

    /// Returns whether a dirty path equals, contains, or lies below `path`.
    fn touches(&self, path: &Path) -> bool {
        // Path ordering is component-wise, so `path`'s descendants sort directly after it.
        path.ancestors().any(|ancestor| self.0.contains(ancestor))
            || self
                .0
                .range::<Path, _>((Bound::Excluded(path), Bound::Unbounded))
                .next()
                .is_some_and(|dirty| dirty.starts_with(path))
    }
}

struct DiscoveryReuse<'a> {
    locations: HashMap<PathBuf, Vec<(&'a DiscoveryCandidate, &'a DiscoveryLocation)>>,
    dirty_paths: DirtyPaths,
    bundles_read: usize,
    bundles_reused: usize,
    accepted_bytes: usize,
    surface_directories_scanned: usize,
    surface_entries_inspected: usize,
}

/// The item diagnostic of a bundle whose last observation stands in for one that couldn't be read.
const RETAINED_BUNDLE_DIAGNOSTIC: &str =
    "Couldn't read this bundle just now; showing what was last read.";

impl<'a> DiscoveryReuse<'a> {
    /// Indexes `previous` by location. Locations of a Harness and scope that `previous` could
    /// not scan are left out: what it reported there is not an observation of the files. Other
    /// diagnostics (a broken link, a skipped folder) are re-reported by the walk itself.
    fn new(previous: Option<&'a DiscoveryScan>, dirty_paths: &'a [PathBuf]) -> Self {
        let mut locations: HashMap<PathBuf, Vec<_>> = HashMap::new();
        if let Some(previous) = previous {
            let unavailable = previous
                .report
                .diagnostics
                .iter()
                .filter_map(|diagnostic| match &diagnostic.kind {
                    DiscoveryDiagnosticKind::DiscoveryUnavailable { scope, .. } => {
                        Some((diagnostic.harness, *scope))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let scanned = |location: &DiscoveryLocation| {
                !unavailable.iter().any(|(harness, scope)| {
                    *scope == location.scope && harness.is_none_or(|id| id == location.harness)
                })
            };
            for candidate in &previous.candidates {
                for location in candidate.item.locations.iter().filter(|l| scanned(l)) {
                    locations
                        .entry(PathBuf::from(&location.logical_path))
                        .or_default()
                        .push((candidate, location));
                }
            }
        }
        Self {
            locations,
            dirty_paths: DirtyPaths::new(dirty_paths),
            bundles_read: 0,
            bundles_reused: 0,
            accepted_bytes: 0,
            surface_directories_scanned: 0,
            surface_entries_inspected: 0,
        }
    }

    /// The previous observation at `root` for this origin and format, if there is one.
    fn previous(
        &self,
        root: &Path,
        origin: &scan::ScanOrigin<'_>,
        format: RepresentationFormat,
    ) -> Option<(&'a DiscoveryCandidate, &'a DiscoveryLocation)> {
        self.locations
            .get(root)?
            .iter()
            .copied()
            .find(|(_, location)| {
                location.harness == origin.harness
                    && location.scope == origin.scope
                    && location.project_id.as_deref() == origin.project_id
                    && location.format == format
            })
    }

    /// The previous observation at `root`, when nothing has touched it since and it was clean.
    fn candidate(
        &mut self,
        root: &Path,
        origin: &scan::ScanOrigin<'_>,
        format: RepresentationFormat,
    ) -> Option<DiscoveryCandidate> {
        let (candidate, location) = self
            .previous(root, origin, format)
            .filter(|(candidate, _)| candidate.item.diagnostics.is_empty())?;
        let real = Path::new(&location.real_path);
        if self.dirty_paths.touches(root) || self.dirty_paths.touches(real) {
            return None;
        }
        // A retargeted bundle symlink invalidates its observation even when the event uses an alias.
        if root.canonicalize().ok().as_deref() != Some(real) {
            return None;
        }
        self.bundles_reused += 1;
        Some(carried_over(candidate, location))
    }

    /// Every previous observation of `origin` at or below `path`, blocked, standing in for a
    /// bundle or folder that couldn't be read this time so its Resources don't read as removed.
    fn retained_under(
        &self,
        path: &Path,
        origin: &scan::ScanOrigin<'_>,
    ) -> Vec<DiscoveryCandidate> {
        self.locations
            .iter()
            .filter(|(root, _)| root.starts_with(path))
            .flat_map(|(_, entries)| entries.iter().copied())
            .filter(|(_, location)| {
                location.harness == origin.harness
                    && location.scope == origin.scope
                    && location.project_id.as_deref() == origin.project_id
            })
            .map(|(candidate, location)| {
                let mut retained = carried_over(candidate, location);
                retained.item.status = domain::discovery::DiscoveryStatus::Blocked;
                if !retained
                    .item
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic == RETAINED_BUNDLE_DIAGNOSTIC)
                {
                    retained
                        .item
                        .diagnostics
                        .push(RETAINED_BUNDLE_DIAGNOSTIC.to_owned());
                }
                retained
            })
            .collect()
    }
}

/// `candidate` as observed at `location` alone.
fn carried_over(
    candidate: &DiscoveryCandidate,
    location: &DiscoveryLocation,
) -> DiscoveryCandidate {
    let item = &candidate.item;
    // A (coalesced) item's id derives from its first location, so it carries over unchanged
    // when that is the location being reused.
    let id = if item
        .locations
        .first()
        .is_some_and(|first| std::ptr::eq(first, location))
    {
        item.id.clone()
    } else {
        format!(
            "{}:{}",
            spec(location.harness).wire_id(),
            sha256(location.real_path.as_bytes())
        )
    };
    // Built field by field so the prior locations are never cloned only to be discarded.
    DiscoveryCandidate {
        item: DiscoveredResource {
            id,
            name: item.name.clone(),
            slug: item.slug.clone(),
            description: item.description.clone(),
            kind: item.kind,
            entrypoint_path: item.entrypoint_path.clone(),
            fingerprint: item.fingerprint.clone(),
            status: item.status,
            files: item.files.clone(),
            locations: vec![location.clone()],
            diagnostics: item.diagnostics.clone(),
            linked_resource_id: item.linked_resource_id.clone(),
        },
        files: Arc::clone(&candidate.files),
        metadata_repair: candidate.metadata_repair.clone(),
        invocation_policy: candidate.invocation_policy,
    }
}

/// Rechecks source hints across all Harnesses, preserving Adapter-owned coalescing.
/// `None` forces byte verification of all discovered bundles.
///
/// # Errors
/// Returns a harness I/O error when a Harness directory cannot be read.
pub fn refresh_native_resources(
    environment: &HarnessEnvironment,
    projects: &[Project],
    previous: Option<&DiscoveryScan>,
    dirty_paths: &[PathBuf],
) -> Result<DiscoveryScan> {
    let mut reuse = DiscoveryReuse::new(previous, dirty_paths);
    let scan = discover_with_reuse(environment, projects, supported_harnesses(), &mut reuse);
    log_discovery_work(&reuse, scan.candidates.len());
    Ok(scan)
}

/// Reobserves invalidated bundles while retaining verified read-only observations elsewhere.
/// `None` bypasses reuse. Callers must use it when watcher continuity or layout identity changes.
///
/// # Errors
/// Returns a harness I/O error when a Harness directory cannot be read.
pub fn refresh_native_resources_for_harness(
    environment: &HarnessEnvironment,
    projects: &[Project],
    harness: HarnessId,
    previous: Option<&DiscoveryScan>,
    dirty_paths: &[PathBuf],
) -> Result<DiscoveryScan> {
    let mut reuse = DiscoveryReuse::new(previous, dirty_paths);
    let scan = discover_with_reuse(environment, projects, [harness], &mut reuse);
    log_discovery_work(&reuse, scan.candidates.len());
    Ok(scan)
}

/// Scans supported native user and project resource locations without writing to them.
///
/// Missing harness directories are normal and produce no candidates. Invalid or blocked
/// candidates remain in the report so the UI can explain why they need review.
///
/// # Errors
///
/// Returns a harness I/O error when a supported directory cannot be read.
pub fn discover_native_resources(
    environment: &HarnessEnvironment,
    projects: &[Project],
) -> Result<DiscoveryScan> {
    let _span = tracing::info_span!(
        "harness.discover_native_resources",
        project_count = projects.len(),
    )
    .entered();
    Ok(discover_native_resources_for_harnesses(
        environment,
        projects,
        supported_harnesses(),
    ))
}

/// Scans exactly one Harness's roots. Aggregate discovery is the only path that coalesces
/// candidates across harnesses.
///
/// # Errors
///
/// Returns a harness I/O error when a Harness directory cannot be read.
pub fn discover_native_resources_for_harness(
    environment: &HarnessEnvironment,
    projects: &[Project],
    harness: HarnessId,
) -> Result<DiscoveryScan> {
    Ok(discover_native_resources_for_harnesses(
        environment,
        projects,
        [harness],
    ))
}

/// Merges per-Harness discovery scans into the same Harness-neutral candidate set produced by
/// aggregate discovery.
///
/// This keeps cross-Harness coalescing in the discovery Module while allowing callers such as the
/// source inventory to reuse unaffected Harness scans.
pub fn merge_native_resource_scans(
    scans: impl IntoIterator<Item = DiscoveryScan>,
) -> DiscoveryScan {
    let mut candidates = Vec::new();
    let mut diagnostics = Vec::new();
    let mut excluded_surfaces = Vec::new();
    for scan in scans {
        candidates.extend(scan.candidates);
        diagnostics.extend(scan.report.diagnostics);
        excluded_surfaces.extend(scan.report.excluded_surfaces);
    }
    finish_scan(candidates, diagnostics, excluded_surfaces)
}

/// Normalizes and coalesces candidates, then publishes them with their report.
///
/// Items are copied into the report once, after coalescing, so the report mirrors the final
/// candidates.
fn finish_scan(
    mut candidates: Vec<DiscoveryCandidate>,
    diagnostics: Vec<DiscoveryDiagnostic>,
    excluded_surfaces: Vec<String>,
) -> DiscoveryScan {
    coalesce_shared_candidates(&mut candidates);
    candidates.sort_by(|left, right| left.item.id.cmp(&right.item.id));
    let items = candidates
        .iter()
        .map(|candidate| candidate.item.clone())
        .collect();
    DiscoveryScan {
        report: DiscoveryReport {
            scanned_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            items,
            diagnostics,
            excluded_surfaces,
        },
        candidates,
    }
}

/// [`project_discovery_watch_roots_for_harnesses`] over every supported Harness.
#[cfg(test)]
pub(crate) fn project_discovery_watch_roots(projects: &[Project]) -> Vec<PathBuf> {
    project_discovery_watch_roots_for_harnesses(projects, supported_harnesses())
}

/// Returns the bounded project paths whose creation or contents can affect native discovery.
///
/// Spec layouts own this list. A project root is intentionally absent: callers can watch the
/// non-recursive parent of each returned path to notice a new harness directory or instruction
/// file without recursively observing repository source, build, or dependency trees.
#[must_use]
pub fn project_discovery_watch_roots_for_harnesses(
    projects: &[Project],
    harnesses: impl IntoIterator<Item = HarnessId>,
) -> Vec<PathBuf> {
    let harnesses = harnesses.into_iter().collect::<Vec<_>>();
    let mut roots = Vec::new();
    for project in projects {
        for harness in harnesses.iter().copied() {
            for layout in spec(harness).project_layouts(Path::new(&project.path)) {
                roots.extend(layout_watch_roots(&layout));
            }
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

/// Returns only discovery-bearing subtrees and instruction files, including missing paths.
///
/// Plugin records are watched separately ([`crate::plugins::plugin_watch_roots`]): their change
/// needs only a plugin observation, never a source scan.
#[must_use]
pub fn discovery_watch_roots_for_harnesses(
    environment: &HarnessEnvironment,
    projects: &[Project],
    harnesses: impl IntoIterator<Item = HarnessId>,
) -> Vec<PathBuf> {
    let harnesses = harnesses.into_iter().collect::<Vec<_>>();
    let mut roots =
        project_discovery_watch_roots_for_harnesses(projects, harnesses.iter().copied());
    for harness in harnesses {
        for root in environment.user_watch_roots(harness) {
            roots.extend(layout_watch_roots(
                &spec(harness).user_layout(environment, &root),
            ));
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

fn layout_watch_roots(layout: &DiscoveryLayout) -> Vec<PathBuf> {
    let mut roots = vec![layout.skill_root.clone()];
    roots.extend(layout.additional_skill_roots.iter().cloned());
    if layout.scan_agents {
        roots.push(layout.agent_root.clone());
    }
    if layout.scan_commands {
        roots.push(layout.command_root.clone());
    }
    roots.extend(
        layout
            .instruction_roots
            .iter()
            .flat_map(|root| layout.instruction_files.iter().map(|name| root.join(name))),
    );
    roots.retain(|root| !root.as_os_str().is_empty());
    roots
}

fn discover_native_resources_for_harnesses(
    environment: &HarnessEnvironment,
    projects: &[Project],
    harnesses: impl IntoIterator<Item = HarnessId>,
) -> DiscoveryScan {
    let mut reuse = DiscoveryReuse::new(None, &[]);
    let scan = discover_with_reuse(environment, projects, harnesses, &mut reuse);
    log_discovery_work(&reuse, scan.candidates.len());
    scan
}

fn log_discovery_work(reuse: &DiscoveryReuse<'_>, candidate_count: usize) {
    tracing::debug!(
        bundles_read = reuse.bundles_read,
        bundles_reused = reuse.bundles_reused,
        accepted_bytes = reuse.accepted_bytes,
        verified_bytes_hashed = reuse.accepted_bytes,
        surface_directories_scanned = reuse.surface_directories_scanned,
        surface_entries_inspected = reuse.surface_entries_inspected,
        candidate_count,
        "discovery observation work"
    );
}

fn discover_with_reuse(
    environment: &HarnessEnvironment,
    projects: &[Project],
    harnesses: impl IntoIterator<Item = HarnessId>,
    reuse: &mut DiscoveryReuse<'_>,
) -> DiscoveryScan {
    let mut candidates = Vec::new();
    let mut diagnostics = Vec::new();
    let mut excluded_surfaces = Vec::new();

    for harness in harnesses {
        for root in environment.user_discovery_roots(harness) {
            if let Err(error) = scan_user_harness(
                reuse,
                &mut candidates,
                &mut diagnostics,
                environment,
                harness,
                &root,
            ) {
                diagnostics.push(discovery_unavailable(harness, Scope::User).at(&root));
                tracing::warn!(
                    harness = %crate::spec::display_name(harness),
                    root = %root.display(),
                    error = %error,
                    "user harness discovery failed"
                );
            }
        }
        for project in projects {
            let root = PathBuf::from(&project.path);
            // A Project folder that is gone, or that Kitling may not list (macOS privacy
            // settings), is said on the Project's own page, not as a failed check.
            if !root.is_dir() || std::fs::read_dir(&root).is_err() {
                continue;
            }
            if let Err(error) = scan_project_harness(
                reuse,
                &mut candidates,
                &mut diagnostics,
                harness,
                &root,
                &project.id,
            ) {
                diagnostics.push(discovery_unavailable(harness, Scope::Project).at(&root));
                tracing::warn!(
                    harness = %crate::spec::display_name(harness),
                    project_id = %project.id,
                    error = %error,
                    "project harness discovery failed"
                );
            }
        }
        excluded_surfaces.push(format!(
            "{} plugins, hooks, MCP processes, and secret-bearing configuration",
            crate::spec::display_name(harness)
        ));
    }
    classify_project_ownership(&mut candidates, projects);

    finish_scan(candidates, diagnostics, excluded_surfaces)
}

/// Records whether git tracks each Project location (the team's) or not (the person's own),
/// asking git once per Project for every location found there. A location is the team's when
/// either its own path or the folder it leads to is.
fn classify_project_ownership(candidates: &mut [DiscoveryCandidate], projects: &[Project]) {
    for project in projects {
        let mut locations = candidates
            .iter_mut()
            .flat_map(|candidate| candidate.item.locations.iter_mut())
            .filter(|location| {
                location.scope == Scope::Project
                    && location.project_id.as_deref() == Some(project.id.as_str())
            })
            .collect::<Vec<_>>();
        if locations.is_empty() {
            continue;
        }
        let paths = locations
            .iter()
            .flat_map(|location| {
                [
                    PathBuf::from(&location.logical_path),
                    PathBuf::from(&location.real_path),
                ]
            })
            .collect::<Vec<_>>();
        let owners = crate::project_ownership::ownership_of(Path::new(&project.path), &paths);
        for (location, owners) in locations.iter_mut().zip(owners.chunks(2)) {
            location.ownership = if owners.contains(&SourceOwnership::Committed) {
                SourceOwnership::Committed
            } else {
                SourceOwnership::Uncommitted
            };
        }
    }
}

fn discovery_unavailable(harness: HarnessId, scope: Scope) -> DiscoveryDiagnostic {
    DiscoveryDiagnostic {
        harness: Some(harness),
        ..DiscoveryDiagnostic::new(DiscoveryDiagnosticKind::DiscoveryUnavailable {
            scope,
            harness_name: crate::spec::display_name(harness).to_owned(),
        })
    }
}

#[cfg(test)]
mod tests;
