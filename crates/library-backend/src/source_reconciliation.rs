//! Native-source reconciliation policy for the `SQLite` backend.
//!
//! This module owns discovery classification, source identity matching, and watcher-root
//! derivation. It is deliberately read-only; authoritative writes remain in the backend façade's
//! mutation lane.
//!
//! A copy that held exactly a Library version and has since changed is an edit to that version,
//! whether Kitling delivered it (its receipt) or adopted it (a tracked source, which records the
//! bytes Kitling last read there). This module finds both; observation then adopts an edit to a
//! copy that held the head as the new head when nothing else asks the person to choose
//! (`SqliteLibraryBackend::adopt_edited_copies`).

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use domain::{
    discovery::{
        DiscoveredResource, DiscoveryCandidate, DiscoveryDiagnostic, DiscoveryDiagnosticKind,
        DiscoveryLocation, DiscoveryScan, DiscoveryStatus,
    },
    harness::HarnessId,
    installation::{InstallationReceipt, InstallationStatus},
    library::{LibrarySnapshot, Project},
    reconciliation::{bundle_manifests_match, receipt_holds_manifest},
    resource::{NativeSourceRef, Scope, SourceOwnership, SourceStatus},
};
use engine::ports::HarnessTargetGateway as _;
use engine::{
    library_runtime::SourceRefreshRequest,
    read_models::{MissingTrackedSource, SourceRefreshCandidate, SourceRefreshResult},
};
use harnesses::{
    capability::NativeHarnessTargetGateway,
    discovery::{
        discovery_watch_roots_for_harnesses, merge_native_resource_scans,
        project_discovery_watch_roots_for_harnesses, refresh_native_resources_for_harness,
    },
    inventory::HarnessEnvironment,
};

/// Rebuildable in-memory observations for the supported Harness Adapter Modules.
///
/// Native filesystem events are invalidation hints, not authoritative deltas. A localized request
/// refreshes only the affected Harness scan and merges the last-good scans for every unaffected
/// Harness before applying the same cross-Harness reconciliation policy.
#[derive(Clone, Debug, Default)]
pub struct SourceInventory {
    scans: HashMap<HarnessId, DiscoveryScan>,
    projects: Vec<Project>,
    initialized: bool,
    cache_limit_exceeded: bool,
    environment: Option<HarnessEnvironment>,
    scan_counts: HashMap<HarnessId, usize>,
    /// Delivered copies the last observation found changed against their receipts, persisted
    /// with that observation's source statuses.
    reviewed_copies: Vec<ReviewedCopy>,
    /// Tracked sources whose copy the last observation read with other bytes than recorded,
    /// persisted with that observation's source statuses.
    observed_copies: Vec<ObservedSourceCopy>,
    /// Each Harness's diagnostics as last reported, so a scan warns only about new ones.
    reported_diagnostics: HashMap<HarnessId, Vec<(DiscoveryDiagnosticKind, Option<PathBuf>)>>,
}

impl SourceInventory {
    #[cfg(test)]
    pub(crate) fn refresh(
        &mut self,
        snapshot: &LibrarySnapshot,
        environment: &HarnessEnvironment,
        request: &SourceRefreshRequest,
    ) -> Result<DiscoveryScan, harnesses::error::HarnessError> {
        self.refresh_for_harnesses(
            snapshot,
            environment,
            request,
            &harnesses::inventory::supported_harnesses(),
        )
    }

    pub(crate) fn refresh_for_harnesses(
        &mut self,
        snapshot: &LibrarySnapshot,
        environment: &HarnessEnvironment,
        request: &SourceRefreshRequest,
        active_harnesses: &[HarnessId],
    ) -> Result<DiscoveryScan, harnesses::error::HarnessError> {
        let projects_changed =
            self.initialized && project_discovery_roots_changed(&self.projects, &snapshot.projects);
        let mut full_scan_reason = if request.full_scan {
            Some("requested")
        } else if self.cache_limit_exceeded {
            Some("cache_budget")
        } else if !self.initialized {
            Some("uninitialized")
        } else if self.environment.as_ref() != Some(environment) {
            Some("environment_changed")
        } else if projects_changed {
            Some("projects_changed")
        } else {
            None
        };
        if projects_changed {
            self.scans.clear();
        }
        self.projects.clone_from(&snapshot.projects);
        self.environment = Some(environment.clone());

        let dirty_harnesses = if full_scan_reason.is_some() {
            None
        } else {
            dirty_harnesses(environment, &snapshot.projects, &request.dirty_roots)
        };
        if full_scan_reason.is_none() {
            full_scan_reason = if request.dirty_roots.is_empty() {
                Some("empty_scope")
            } else if dirty_harnesses.is_none() {
                Some("unknown_scope")
            } else if active_harnesses
                .iter()
                .any(|harness| !self.scans.contains_key(harness))
            {
                Some("missing_harness_observation")
            } else {
                None
            };
        }

        let harnesses = if full_scan_reason.is_some() {
            active_harnesses.to_vec()
        } else {
            dirty_harnesses.map_or_else(
                || unreachable!("dirty harnesses were checked before selecting a partial scan"),
                |harnesses| {
                    harnesses
                        .into_iter()
                        .filter(|harness| active_harnesses.contains(harness))
                        .collect()
                },
            )
        };
        let _span = tracing::info_span!(
            "sources.observation",
            full_scan_reason = full_scan_reason.unwrap_or("localized"),
            dirty_root_count = request.dirty_roots.len(),
            project_count = snapshot.projects.len(),
            harness_count = harnesses.len(),
        )
        .entered();
        for harness in harnesses {
            let started = std::time::Instant::now();
            let mut scan = refresh_native_resources_for_harness(
                environment,
                &snapshot.projects,
                harness,
                if full_scan_reason.is_some() {
                    None
                } else {
                    self.scans.get(&harness)
                },
                request.changed_paths(),
            )?;
            retain_last_good_observation(&mut scan, self.scans.get(&harness));
            self.report_diagnostics(harness, &scan.report.diagnostics);
            tracing::debug!(
                ?harness,
                candidate_count = scan.candidates.len(),
                diagnostic_count = scan.report.diagnostics.len(),
                elapsed_us = started.elapsed().as_micros(),
                "harness observed"
            );
            *self.scan_counts.entry(harness).or_default() += 1;
            self.scans.insert(harness, scan);
        }
        self.initialized = true;

        self.scans
            .retain(|harness, _| active_harnesses.contains(harness));
        let scans = active_harnesses
            .iter()
            .filter_map(|harness| self.scans.get(harness).cloned())
            .collect::<Vec<_>>();
        let merged = merge_native_resource_scans(scans);
        self.enforce_cache_budget();
        Ok(merged)
    }

    /// Logs a Harness scan's diagnostics: each one this Harness did not report last time at warn,
    /// with its path, and the rest at debug, so a lasting broken link is not repeated each scan.
    fn report_diagnostics(&mut self, harness: HarnessId, diagnostics: &[DiscoveryDiagnostic]) {
        let previous = self
            .reported_diagnostics
            .remove(&harness)
            .unwrap_or_default();
        let mut current = Vec::with_capacity(diagnostics.len());
        for diagnostic in diagnostics {
            let key = (diagnostic.kind.clone(), diagnostic.path.clone());
            let path = diagnostic.path.as_deref().map(Path::display);
            let message = if diagnostic.is_incomplete_observation() {
                "harness discovery incomplete"
            } else {
                "harness discovery skipped an entry"
            };
            if previous.contains(&key) || current.contains(&key) {
                tracing::debug!(?harness, %diagnostic, path = path.map(tracing::field::display), "{message}");
            } else {
                tracing::warn!(?harness, %diagnostic, path = path.map(tracing::field::display), "{message}");
            }
            current.push(key);
        }
        if !current.is_empty() {
            self.reported_diagnostics.insert(harness, current);
        }
    }

    fn enforce_cache_budget(&mut self) {
        let cached_candidates = self
            .scans
            .values()
            .map(|scan| scan.candidates.len())
            .sum::<usize>();
        let cached_bytes = self
            .scans
            .values()
            .flat_map(|scan| &scan.candidates)
            .flat_map(|candidate| candidate.files.iter())
            .map(|file| file.content.len())
            .sum::<usize>();
        self.cache_limit_exceeded = cached_candidates > 10_000 || cached_bytes > 256 * 1024 * 1024;
        if self.cache_limit_exceeded {
            tracing::debug!(
                cached_candidates,
                cached_bytes,
                "source observation cache budget exceeded"
            );
            self.scans.clear();
        }
    }

    pub(crate) fn reviewed_copies(&self) -> &[ReviewedCopy] {
        &self.reviewed_copies
    }

    pub(crate) fn observed_copies(&self) -> &[ObservedSourceCopy] {
        &self.observed_copies
    }

    #[cfg(test)]
    pub(crate) const fn scan_counts(&self) -> &HashMap<HarnessId, usize> {
        &self.scan_counts
    }
}

/// Keeps the last good observation of whatever a Harness scan couldn't read, marked blocked, so it
/// doesn't read as removed.
///
/// A Harness or scope that couldn't be scanned at all replaces the whole scan with the last good
/// one. A single unreadable bundle keeps only the last observation at or below its path, next to
/// the fresh rest of the scan. A skipped entry such as a broken symbolic link is a complete
/// observation of that entry, so nothing is retained for it.
fn retain_last_good_observation(scan: &mut DiscoveryScan, previous: Option<&DiscoveryScan>) {
    let Some(previous) = previous else {
        return;
    };
    if scan
        .report
        .diagnostics
        .iter()
        .any(DiscoveryDiagnostic::is_incomplete_observation)
    {
        let diagnostics = std::mem::take(&mut scan.report.diagnostics);
        *scan = previous.clone();
        scan.report.diagnostics = diagnostics;
        scan.candidates.iter_mut().for_each(block_retained);
        return;
    }
    let unreadable = scan
        .report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.kind == DiscoveryDiagnosticKind::UnreadableBundle)
        .filter_map(|diagnostic| diagnostic.path.as_deref())
        .collect::<Vec<_>>();
    if unreadable.is_empty() {
        return;
    }
    let observed_at = |candidate: &DiscoveryCandidate, location: &DiscoveryLocation| {
        candidate.item.locations.iter().any(|observed| {
            observed.logical_path == location.logical_path
                && observed.harness == location.harness
                && observed.scope == location.scope
                && observed.project_id == location.project_id
        })
    };
    let retained = previous
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.item.locations.iter().any(|location| {
                unreadable
                    .iter()
                    .any(|path| Path::new(&location.logical_path).starts_with(path))
            }) && !scan.candidates.iter().any(|fresh| {
                candidate
                    .item
                    .locations
                    .iter()
                    .any(|location| observed_at(fresh, location))
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    for mut candidate in retained {
        block_retained(&mut candidate);
        scan.candidates.push(candidate);
    }
}

fn block_retained(candidate: &mut DiscoveryCandidate) {
    const DIAGNOSTIC: &str = "Source check incomplete; retaining previously observed contents.";
    candidate.item.status = DiscoveryStatus::Blocked;
    if !candidate
        .item
        .diagnostics
        .iter()
        .any(|existing| existing == DIAGNOSTIC)
    {
        candidate.item.diagnostics.push(DIAGNOSTIC.to_owned());
    }
}

fn project_discovery_roots_changed(previous: &[Project], current: &[Project]) -> bool {
    previous.len() != current.len()
        || previous
            .iter()
            .zip(current)
            .any(|(previous, current)| previous.id != current.id || previous.path != current.path)
}

/// The harnesses whose scan a change at each of `dirty_roots` affects: those with a discovery
/// root (a layout folder or instruction file) at or above it. `None` when any change lies under
/// no harness's root, so the caller falls back to a full scan.
fn dirty_harnesses(
    environment: &HarnessEnvironment,
    projects: &[Project],
    dirty_roots: &[PathBuf],
) -> Option<HashSet<HarnessId>> {
    if dirty_roots.is_empty() {
        return None;
    }
    let watched = harnesses::inventory::supported_harnesses()
        .into_iter()
        .map(|harness| {
            let roots = discovery_watch_roots_for_harnesses(environment, projects, [harness])
                .into_iter()
                .map(|root| {
                    let canonical = root.canonicalize().ok();
                    (root, canonical)
                })
                .collect::<Vec<_>>();
            (harness, roots)
        })
        .collect::<Vec<_>>();
    let mut harnesses = HashSet::new();
    for dirty_root in dirty_roots {
        let canonical_dirty = dirty_root.canonicalize().ok();
        let mut matched = false;
        for (harness, roots) in &watched {
            let under = roots.iter().any(|(root, canonical)| {
                dirty_root.starts_with(root)
                    || canonical_dirty
                        .as_ref()
                        .zip(canonical.as_ref())
                        .is_some_and(|(dirty, root)| dirty.starts_with(root))
            });
            if under {
                harnesses.insert(*harness);
                matched = true;
            }
        }
        if !matched {
            return None;
        }
    }
    Some(harnesses)
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct SourceLocationKey {
    harness: domain::harness::HarnessId,
    scope: domain::resource::Scope,
    project_id: Option<String>,
    format: domain::resource::RepresentationFormat,
    path: String,
}

pub(crate) fn logical_artifact_path(path: &str) -> String {
    let path = Path::new(path);
    path.parent()
        .and_then(|parent| parent.canonicalize().ok())
        .and_then(|parent| path.file_name().map(|name| parent.join(name)))
        .map_or_else(
            || path.to_string_lossy().into_owned(),
            |path| path.to_string_lossy().into_owned(),
        )
}

/// The paths of a receipt's delivered copy: its logical path and, when it resolves, its full
/// physical path, so a link that points at the copy is recognised too.
fn receipt_paths(artifact_root: &str) -> [String; 2] {
    let logical = logical_artifact_path(artifact_root);
    let physical = fs::canonicalize(artifact_root).map_or_else(
        |_| logical.clone(),
        |path| path.to_string_lossy().into_owned(),
    );
    [logical, physical]
}

/// The Resources with an adopted source at each logical path, whatever the Harness: a receipt
/// at a path its own Resource tracks is a shared delivery, which that source reports.
fn source_owners(snapshot: &LibrarySnapshot) -> HashMap<String, HashSet<&str>> {
    let mut owners = HashMap::<String, HashSet<&str>>::new();
    for resource in &snapshot.resources {
        for source in &resource.sources {
            owners
                .entry(logical_artifact_path(&source.logical_path))
                .or_default()
                .insert(resource.id.as_str());
        }
    }
    owners
}

/// Whether `receipt` is a shared delivery into a source its own Resource tracks.
fn receipt_is_own_source(
    owners: &HashMap<String, HashSet<&str>>,
    receipt: &InstallationReceipt,
) -> bool {
    owners
        .get(&logical_artifact_path(&receipt.artifact_root))
        .is_some_and(|owners| owners.contains(receipt.resource_id.as_str()))
}

/// Hides Kitling's delivered copies from discovery.
///
/// Receipts are written per Harness, but other Harnesses read the same folders (Cursor, Pi and
/// `DeepSeek` read Codex's `~/.agents/skills`; Cursor reads Claude Code's plugin folder), so a
/// copy is hidden by its path, logical or physical, whichever Harness found it. Only a source of
/// the receipt's own Resource at that path keeps it visible; another Resource's source there
/// (one adopted from Kitling's copy by mistake) does not.
fn suppress_managed_installations(scan: &mut DiscoveryScan, snapshot: &LibrarySnapshot) {
    let owners = source_owners(snapshot);
    let managed = snapshot
        .installation_receipts
        .iter()
        .filter(|receipt| {
            snapshot
                .targets
                .iter()
                .any(|target| target.id == receipt.target_id)
                && !receipt_is_own_source(&owners, receipt)
        })
        .flat_map(|receipt| receipt_paths(&receipt.artifact_root))
        .collect::<HashSet<_>>();
    if managed.is_empty() {
        return;
    }
    let mut candidate_paths = HashMap::<String, String>::new();
    scan.candidates.retain_mut(|candidate| {
        candidate.item.locations.retain(|location| {
            let logical_path = candidate_paths
                .entry(location.logical_path.clone())
                .or_insert_with(|| logical_artifact_path(&location.logical_path));
            !managed.contains(logical_path.as_str())
                && !managed.contains(location.real_path.as_str())
        });
        !candidate.item.locations.is_empty()
    });
}

/// A delivered copy's receipt status as one observation found it on disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewedCopy {
    /// The receipt as reviewed; one written since is left to the next observation.
    pub(crate) receipt: InstallationReceipt,
    pub(crate) status: InstallationStatus,
}

/// Re-checks Kitling's delivered copies against their receipts.
///
/// Discovery leaves a copy at a receipt's location to that receipt
/// ([`suppress_managed_installations`]), so this is how an edit made in the harness reaches it:
/// a changed copy becomes `Modified`, and a `Modified` one that matches its receipt again, or is
/// gone, becomes `InSync` or `Missing`. Nothing else changes here: observation then adopts an
/// edit to a copy that held the head as the new head when it can (`adopt_edited_copies`), and
/// any other edit waits for the user. A copy at an adopted source's location is that source's
/// to report. A localized request reviews only the copies under its changed paths (a linked
/// alias also under its owner's), so a watcher event re-hashes no more than the copies it names.
fn review_delivered_copies(
    snapshot: &LibrarySnapshot,
    environment: &HarnessEnvironment,
    request: &SourceRefreshRequest,
    active_harnesses: &[HarnessId],
) -> Vec<ReviewedCopy> {
    let changed_paths = (!request.full_scan && !request.changed_paths().is_empty())
        .then(|| request.changed_paths());
    let in_scope = |receipt: &InstallationReceipt| {
        changed_paths.is_none_or(|changed_paths| {
            std::iter::once(receipt.artifact_root.as_str())
                .chain(
                    receipt
                        .linked_alias
                        .as_ref()
                        .map(|link| link.owner_path.as_str()),
                )
                .flat_map(|root| {
                    [
                        PathBuf::from(root),
                        PathBuf::from(logical_artifact_path(root)),
                    ]
                })
                .any(|root| {
                    changed_paths
                        .iter()
                        .any(|path| path.starts_with(&root) || root.starts_with(path))
                })
        })
    };
    let receipts = snapshot
        .installation_receipts
        .iter()
        .filter(|receipt| active_harnesses.contains(&receipt.harness) && in_scope(receipt))
        .collect::<Vec<_>>();
    if receipts.is_empty() {
        return Vec::new();
    }
    let owners = source_owners(snapshot);
    let gateway = NativeHarnessTargetGateway::new(environment.clone());
    receipts
        .into_iter()
        .filter_map(|receipt| {
            let target = snapshot
                .targets
                .iter()
                .find(|target| target.id == receipt.target_id)?;
            if receipt_is_own_source(&owners, receipt) {
                return None;
            }
            let resource = snapshot
                .resources
                .iter()
                .find(|resource| resource.id == receipt.resource_id)?;
            let observed = match gateway.inspect(resource, target, Some(receipt)).ok()? {
                // Finder's `.DS_Store`, Python's `__pycache__/` and line endings are no edit.
                InstallationStatus::Modified
                    if receipt.linked_alias.is_none()
                        && crate::edit_review::only_noise_changed(
                            Path::new(&receipt.artifact_root),
                            receipt,
                        ) =>
                {
                    InstallationStatus::InSync
                }
                observed => observed,
            };
            let status = match (receipt.status, observed) {
                (InstallationStatus::Modified, InstallationStatus::Modified) => return None,
                (_, InstallationStatus::Modified)
                | (
                    InstallationStatus::Modified,
                    InstallationStatus::InSync | InstallationStatus::Missing,
                ) => observed,
                _ => return None,
            };
            Some(ReviewedCopy {
                receipt: receipt.clone(),
                status,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SourceMatch {
    resource_index: usize,
    source_index: usize,
}

/// Per-refresh lookup tables for source identity and canonical resource matching.
///
/// Discovery has already paid the filesystem cost of reading and hashing each candidate. The
/// reconciliation pass should therefore only perform in-memory identity lookups; in particular,
/// it must not walk native source trees again to compare modification times.
struct ReconciliationIndex {
    sources_by_location: HashMap<SourceLocationKey, Vec<SourceMatch>>,
    resources_by_kind_slug: HashMap<(domain::resource::ResourceKind, String), Vec<usize>>,
    resources_by_kind_fingerprint: HashMap<(domain::resource::ResourceKind, String), Vec<usize>>,
}

impl ReconciliationIndex {
    fn new(snapshot: &LibrarySnapshot) -> Self {
        let mut index = Self {
            sources_by_location: HashMap::new(),
            resources_by_kind_slug: HashMap::new(),
            resources_by_kind_fingerprint: HashMap::new(),
        };
        for (resource_index, resource) in snapshot.resources.iter().enumerate() {
            index
                .resources_by_kind_slug
                .entry((resource.kind, resource.slug.to_string()))
                .or_default()
                .push(resource_index);
            index
                .resources_by_kind_fingerprint
                .entry((resource.kind, resource.bundle_digest.to_string()))
                .or_default()
                .push(resource_index);
            for (source_index, source) in resource.sources.iter().enumerate() {
                for key in source_location_keys(
                    source.harness,
                    source.scope,
                    source.project_id.as_deref(),
                    source.format,
                    [&source.real_path, &source.logical_path],
                ) {
                    let matches = index.sources_by_location.entry(key).or_default();
                    if !matches.contains(&SourceMatch {
                        resource_index,
                        source_index,
                    }) {
                        matches.push(SourceMatch {
                            resource_index,
                            source_index,
                        });
                    }
                }
            }
        }
        index
    }

    fn source_matches(&self, location: &domain::discovery::DiscoveryLocation) -> Vec<SourceMatch> {
        let mut matches = Vec::new();
        for key in source_location_keys(
            location.harness,
            location.scope,
            location.project_id.as_deref(),
            location.format,
            [&location.real_path, &location.logical_path],
        ) {
            if let Some(key_matches) = self.sources_by_location.get(&key) {
                for source_match in key_matches {
                    if !matches.contains(source_match) {
                        matches.push(*source_match);
                    }
                }
            }
        }
        matches
    }
}

fn source_location_keys<'a>(
    harness: domain::harness::HarnessId,
    scope: domain::resource::Scope,
    project_id: Option<&str>,
    format: domain::resource::RepresentationFormat,
    paths: impl IntoIterator<Item = &'a String>,
) -> Vec<SourceLocationKey> {
    let mut keys = Vec::new();
    for path in paths {
        let raw = SourceLocationKey {
            harness,
            scope,
            project_id: project_id.map(ToOwned::to_owned),
            format,
            path: path.clone(),
        };
        if !keys.contains(&raw) {
            keys.push(raw);
        }
        if let Ok(canonical) = Path::new(path).canonicalize() {
            let canonical = SourceLocationKey {
                harness,
                scope,
                project_id: project_id.map(ToOwned::to_owned),
                format,
                path: canonical.to_string_lossy().into_owned(),
            };
            if !keys.contains(&canonical) {
                keys.push(canonical);
            }
        }
    }
    keys
}

/// Discovers the active harnesses' native artifacts and classifies them against authoritative
/// library state.
///
/// # Errors
///
/// Returns the harness discovery error when a supported harness cannot be scanned.
pub(crate) fn refresh_snapshot_resources(
    snapshot: &LibrarySnapshot,
    harness_environment: &HarnessEnvironment,
    inventory: &mut SourceInventory,
    request: &SourceRefreshRequest,
    active_harnesses: &[HarnessId],
) -> Result<SourceRefreshResult, harnesses::error::HarnessError> {
    let mut scan = inventory.refresh_for_harnesses(
        snapshot,
        harness_environment,
        request,
        active_harnesses,
    )?;
    suppress_managed_installations(&mut scan, snapshot);
    inventory.reviewed_copies =
        review_delivered_copies(snapshot, harness_environment, request, active_harnesses);
    let index = ReconciliationIndex::new(snapshot);
    for candidate in &mut scan.candidates {
        classify_candidate_with_index(&mut candidate.item, snapshot, &index);
    }
    inventory.observed_copies = observed_source_copies(snapshot, &index, &scan.candidates);
    scan.report.items = scan
        .candidates
        .iter()
        .map(|candidate| candidate.item.clone())
        .collect();
    let candidates = scan
        .candidates
        .into_iter()
        .map(|candidate| SourceRefreshCandidate {
            tracking: candidate.item.status.tracking(),
            candidate,
        })
        .collect();
    // A copy in a folder a harness manages itself that disappears is forgotten instead
    // ([`forgotten_managed_sources`]): it was never the person's to restore.
    let managed = harness_environment.harness_managed_folders();
    let missing_sources = snapshot
        .resources
        .iter()
        .flat_map(|resource| {
            resource
                .sources
                .iter()
                .filter(|source| {
                    active_harnesses.contains(&source.harness)
                        && source.status != SourceStatus::Missing
                        && !managed.holds_source(source)
                        && (!source_path_exists(source)
                            || !source_is_active(source, harness_environment))
                })
                .map(|source| {
                    let mut source = source.clone();
                    source.status = SourceStatus::Missing;
                    MissingTrackedSource {
                        resource_id: resource.id.to_string(),
                        resource_name: resource.name.clone(),
                        source,
                    }
                })
        })
        .collect();
    // A broken link at a tracked source's location is reported through that source becoming
    // `Missing`; only untracked broken links remain diagnostics.
    scan.report.diagnostics.retain(|diagnostic| {
        diagnostic.kind != DiscoveryDiagnosticKind::BrokenSymlink
            || diagnostic
                .path
                .as_deref()
                .is_none_or(|path| !is_tracked_source_path(snapshot, path))
    });
    let mut watch_roots = active_harnesses
        .iter()
        .copied()
        .flat_map(|harness| harness_environment.user_watch_roots(harness))
        .collect::<Vec<_>>();
    watch_roots.extend(project_discovery_watch_roots_for_harnesses(
        &snapshot.projects,
        active_harnesses.iter().copied(),
    ));
    watch_roots.sort();
    watch_roots.dedup();

    Ok(SourceRefreshResult {
        report: scan.report,
        candidates,
        missing_sources,
        watch_roots,
        settling_edits: None,
    })
}

/// A tracked Source persisted as `Missing` whose native copy can be observed again; it is in
/// sync again, whatever its bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveredTrackedSource {
    pub(crate) resource_id: String,
    pub(crate) source_id: String,
}

/// Finds `Missing` sources that reappeared (a branch switch, a remount) in a refresh result.
///
/// Only a readable candidate at the source's own location is evidence of recovery; an invalid or
/// blocked observation leaves the source `Missing`.
pub(crate) fn recovered_tracked_sources(
    snapshot: &LibrarySnapshot,
    result: &SourceRefreshResult,
    harness_environment: &HarnessEnvironment,
    active_harnesses: &[HarnessId],
) -> Vec<RecoveredTrackedSource> {
    let any_missing = snapshot
        .resources
        .iter()
        .flat_map(|resource| &resource.sources)
        .any(|source| source.status == SourceStatus::Missing);
    if !any_missing {
        return Vec::new();
    }
    let index = ReconciliationIndex::new(snapshot);
    let mut recovered = Vec::new();
    for candidate in &result.candidates {
        let item = &candidate.candidate.item;
        if matches!(
            item.status,
            DiscoveryStatus::Invalid | DiscoveryStatus::Blocked
        ) {
            continue;
        }
        for location in &item.locations {
            for SourceMatch {
                resource_index,
                source_index,
            } in index.source_matches(location)
            {
                let resource = &snapshot.resources[resource_index];
                let source = &resource.sources[source_index];
                if source.status != SourceStatus::Missing
                    || !active_harnesses.contains(&source.harness)
                    || !source_path_exists(source)
                    || !source_is_active(source, harness_environment)
                    || recovered
                        .iter()
                        .any(|existing: &RecoveredTrackedSource| existing.source_id == source.id)
                {
                    continue;
                }
                recovered.push(RecoveredTrackedSource {
                    resource_id: resource.id.to_string(),
                    source_id: source.id.clone(),
                });
            }
        }
    }
    recovered
}

/// A tracked Source in a folder a harness manages itself that the Library stops tracking.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ForgottenTrackedSource {
    pub(crate) resource_id: String,
    pub(crate) source_id: String,
}

/// Sources in a folder a harness manages itself (Claude's `skills/synced`) whose copy is gone,
/// or already `Missing`: discovery no longer adopts such folders, so the Library stops tracking
/// them rather than flagging a copy that was never the person's. Their files are not touched.
pub(crate) fn forgotten_managed_sources(
    snapshot: &LibrarySnapshot,
    harness_environment: &HarnessEnvironment,
) -> Vec<ForgottenTrackedSource> {
    let managed = harness_environment.harness_managed_folders();
    snapshot
        .resources
        .iter()
        .flat_map(|resource| {
            resource
                .sources
                .iter()
                .filter(|source| {
                    managed.holds_source(source)
                        && (source.status == SourceStatus::Missing || !source_path_exists(source))
                })
                .map(|source| ForgottenTrackedSource {
                    resource_id: resource.id.to_string(),
                    source_id: source.id.clone(),
                })
        })
        .collect()
}

/// A harness that loses at least this many of its only user copies in one observation, and at
/// least half of those it had, was reinstalled or had its folder wiped, not pruned by hand.
const MASS_LOSS_MIN: usize = 5;

/// What an observation does about tracked copies that are gone, so that none of them waits on
/// the person. A Project's copy that is gone and is not settled here stays `Missing`: an
/// unmounted disk or a branch switch brings it back ([`recovered_tracked_sources`]).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct VanishedCopies {
    /// Copies gone beside another live copy their harness keeps of the Resource in the same
    /// place: the harness still has the Resource, so the record goes.
    pub(crate) forgotten: Vec<ForgottenTrackedSource>,
    /// Harnesses whose only user copy of a Resource the person just deleted: Kitling stops
    /// sending the Resource there rather than putting it back.
    pub(crate) deselected: Vec<DeselectedHarness>,
}

/// A harness that stops being sent one Resource because its only user copy was deleted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeselectedHarness {
    pub(crate) resource_id: String,
    pub(crate) harness: HarnessId,
}

/// Settles the copies `missing_sources` (this observation's) and earlier `Missing` sources
/// leave behind; `recovered` ones are back. A harness that lost most of its copies at once
/// keeps being sent them all, so delivery puts them back.
pub(crate) fn settle_vanished_copies(
    snapshot: &LibrarySnapshot,
    missing_sources: &[MissingTrackedSource],
    recovered: &[RecoveredTrackedSource],
) -> VanishedCopies {
    let mut settled = VanishedCopies::default();
    for resource in &snapshot.resources {
        let resource_id = resource.id.as_str();
        let newly_missing = |source: &NativeSourceRef| {
            missing_sources
                .iter()
                .any(|missing| missing.resource_id == resource_id && missing.source.id == source.id)
        };
        let live = |source: &NativeSourceRef| {
            (source.status != SourceStatus::Missing && !newly_missing(source))
                || recovered.iter().any(|recovered| {
                    recovered.resource_id == resource_id && recovered.source_id == source.id
                })
        };
        for source in resource.sources.iter().filter(|source| !live(source)) {
            let beside_live_copy = resource.sources.iter().any(|other| {
                other.id != source.id
                    && other.harness == source.harness
                    && other.scope == source.scope
                    && other.project_id == source.project_id
                    && live(other)
            });
            if beside_live_copy {
                settled.forgotten.push(ForgottenTrackedSource {
                    resource_id: resource_id.to_owned(),
                    source_id: source.id.clone(),
                });
            } else if source.scope == Scope::User
                && newly_missing(source)
                && !has_delivered_user_copy(snapshot, resource_id, source.harness)
                && !settled.deselected.iter().any(|deselected| {
                    deselected.resource_id == resource_id && deselected.harness == source.harness
                })
            {
                settled.deselected.push(DeselectedHarness {
                    resource_id: resource_id.to_owned(),
                    harness: source.harness,
                });
            }
        }
    }
    let wiped = settled
        .deselected
        .iter()
        .map(|deselected| deselected.harness)
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|harness| {
            let lost = settled
                .deselected
                .iter()
                .filter(|deselected| deselected.harness == *harness)
                .count();
            let had = snapshot
                .resources
                .iter()
                .filter(|resource| {
                    resource.sources.iter().any(|source| {
                        source.harness == *harness
                            && source.scope == Scope::User
                            && source.status != SourceStatus::Missing
                    })
                })
                .count();
            lost >= MASS_LOSS_MIN && lost * 2 >= had
        })
        .collect::<Vec<_>>();
    settled
        .deselected
        .retain(|deselected| !wiped.contains(&deselected.harness));
    settled
}

/// Each `deselected` Resource with the ids of its harness's user Targets in `environment`, the
/// Targets it stops being sent to. Targets are discovered only when there is one.
pub(crate) fn deselected_user_targets<'a>(
    deselected: &'a [DeselectedHarness],
    environment: &HarnessEnvironment,
) -> Vec<(&'a str, Vec<String>)> {
    if deselected.is_empty() {
        return Vec::new();
    }
    let targets = harnesses::inventory::discover_targets(&[], environment);
    deselected
        .iter()
        .map(|deselected| {
            let target_ids = targets
                .iter()
                .filter(|target| {
                    target.harness == deselected.harness && target.scope == Scope::User
                })
                .map(|target| target.id.to_string())
                .collect();
            (deselected.resource_id.as_str(), target_ids)
        })
        .collect()
}

/// Whether Kitling delivered `resource_id` to one of `harness`'s user Targets, so the harness
/// still has a copy of it.
fn has_delivered_user_copy(
    snapshot: &LibrarySnapshot,
    resource_id: &str,
    harness: HarnessId,
) -> bool {
    snapshot.installation_receipts.iter().any(|receipt| {
        receipt.resource_id == resource_id
            && receipt.harness == harness
            && receipt.scope == Scope::User
            && !matches!(
                receipt.status,
                InstallationStatus::Missing | InstallationStatus::NotInstalled
            )
    })
}

/// A source whose ownership a refresh found changed: a commit made the person's files the
/// team's, or `git rm --cached` gave them back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceOwnershipChange {
    pub(crate) resource_id: String,
    pub(crate) source_id: String,
    pub(crate) ownership: SourceOwnership,
}

/// Finds the sources whose ownership differs from the one this refresh observed at their
/// location, so Libraries adopted before a commit (or before ownership was recorded at all)
/// learn which files are the team's. Only a readable candidate is evidence.
pub(crate) fn source_ownership_changes(
    snapshot: &LibrarySnapshot,
    result: &SourceRefreshResult,
) -> Vec<SourceOwnershipChange> {
    let index = ReconciliationIndex::new(snapshot);
    let mut changes = Vec::<SourceOwnershipChange>::new();
    for candidate in &result.candidates {
        let item = &candidate.candidate.item;
        if matches!(
            item.status,
            DiscoveryStatus::Invalid | DiscoveryStatus::Blocked
        ) {
            continue;
        }
        for location in &item.locations {
            for SourceMatch {
                resource_index,
                source_index,
            } in index.source_matches(location)
            {
                let resource = &snapshot.resources[resource_index];
                let source = &resource.sources[source_index];
                if source.ownership == location.ownership
                    || changes.iter().any(|change| change.source_id == source.id)
                {
                    continue;
                }
                changes.push(SourceOwnershipChange {
                    resource_id: resource.id.to_string(),
                    source_id: source.id.clone(),
                    ownership: location.ownership,
                });
            }
        }
    }
    changes
}

/// A tracked source whose copy one observation read with other bytes than Kitling last read
/// there ([`NativeSourceRef::observed_digest`]), which that observation records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObservedSourceCopy {
    pub(crate) resource_id: String,
    pub(crate) source_id: String,
    /// The copy's bundle digest as discovery read it.
    pub(crate) digest: String,
    /// Whether the copy held its Resource's head when last read: then it is an edit to that
    /// version, which observation adopts as the new head when it can
    /// (`SqliteLibraryBackend::adopt_edited_copies`). A copy read for the first time, one that
    /// already differed (joined by name with other bytes, or edited from an older version),
    /// and one reappearing after it went missing are not fast-forward edits.
    pub(crate) edited: bool,
    /// Whether the copy already had a recorded `observed_digest` (not a first-read migration or
    /// reappearance from `Missing`) and now holds bytes different from the Resource's head.
    /// Observation backs such edits up as saved copies and syncs Kitling's head over them when
    /// they do not fast-forward.
    pub(crate) changed_from_recorded: bool,
}

/// Finds the tracked sources whose copy this refresh read with other bytes than recorded,
/// among its classified `candidates`. Only a readable candidate whose locations its Resource all
/// tracks (classified `Adopted`) is evidence.
fn observed_source_copies(
    snapshot: &LibrarySnapshot,
    index: &ReconciliationIndex,
    candidates: &[DiscoveryCandidate],
) -> Vec<ObservedSourceCopy> {
    let mut copies = Vec::<ObservedSourceCopy>::new();
    for candidate in candidates {
        let item = &candidate.item;
        if !matches!(item.status, DiscoveryStatus::Adopted) {
            continue;
        }
        for location in &item.locations {
            for SourceMatch {
                resource_index,
                source_index,
            } in index.source_matches(location)
            {
                let resource = &snapshot.resources[resource_index];
                let source = &resource.sources[source_index];
                if item.linked_resource_id.as_deref() != Some(resource.id.as_str())
                    || source.observed_digest.as_deref() == Some(item.fingerprint.as_str())
                    || copies.iter().any(|copy| copy.source_id == source.id)
                {
                    continue;
                }
                copies.push(ObservedSourceCopy {
                    resource_id: resource.id.to_string(),
                    source_id: source.id.clone(),
                    digest: item.fingerprint.clone(),
                    edited: source.status != SourceStatus::Missing
                        && source.observed_digest.as_deref()
                            == Some(resource.bundle_digest.as_str()),
                    changed_from_recorded: source.status != SourceStatus::Missing
                        && source.observed_digest.is_some()
                        && item.fingerprint != resource.bundle_digest,
                });
            }
        }
    }
    copies
}

fn classify_candidate_with_index(
    item: &mut DiscoveredResource,
    snapshot: &LibrarySnapshot,
    index: &ReconciliationIndex,
) {
    let requires_review = matches!(
        item.status,
        DiscoveryStatus::Invalid | DiscoveryStatus::Blocked
    );
    let location_matches = item
        .locations
        .iter()
        .map(|location| index.source_matches(location))
        .collect::<Vec<_>>();
    let source_match = location_matches
        .iter()
        .find_map(|matches| matches.first().copied());
    if let Some(SourceMatch { resource_index, .. }) = source_match {
        let resource = &snapshot.resources[resource_index];
        item.linked_resource_id = Some(resource.id.to_string());
        if !requires_review {
            // A tracked location stays its Resource's copy whatever its bytes; adoption never
            // reads it again. An edit made there is the source's to report: observation adopts
            // one to a copy that held the head as the new head ([`observed_source_copies`]), and
            // any other edit leaves the copy the person's own.
            let all_locations_tracked = location_matches.iter().all(|matches| {
                matches
                    .iter()
                    .any(|source_match| source_match.resource_index == resource_index)
            });
            item.status = if all_locations_tracked {
                DiscoveryStatus::Adopted
            } else {
                DiscoveryStatus::Updated
            };
        }
        return;
    }
    if requires_review {
        return;
    }
    // Kitling's own delivered bytes, found where no receipt says they are (another Harness's
    // folder, a link, or a copy whose receipt was lost), already belong to that Resource.
    if let Some(receipt) = snapshot
        .installation_receipts
        .iter()
        .find(|receipt| receipt_holds_manifest(receipt, &item.files))
    {
        item.status = DiscoveryStatus::Superseded;
        item.linked_resource_id = Some(receipt.resource_id.to_string());
        return;
    }

    let mut canonical_indices = index
        .resources_by_kind_slug
        .get(&(item.kind, item.slug.clone()))
        .into_iter()
        .flatten()
        .chain(
            index
                .resources_by_kind_fingerprint
                .get(&(item.kind, item.fingerprint.clone()))
                .into_iter()
                .flatten(),
        )
        .copied()
        .collect::<Vec<_>>();
    canonical_indices.sort_unstable();
    canonical_indices.dedup();
    let canonical = canonical_indices
        .into_iter()
        .map(|resource_index| (resource_index, &snapshot.resources[resource_index]))
        .find(|(_, resource)| {
            resource.kind == item.kind
                && (resource.slug == item.slug
                    || bundle_manifests_match(&item.files, &resource.files))
        });
    match canonical {
        Some((_, resource)) => {
            item.status = DiscoveryStatus::Updated;
            item.linked_resource_id = Some(resource.id.to_string());
        }
        None => item.status = DiscoveryStatus::New,
    }
}

fn is_tracked_source_path(snapshot: &LibrarySnapshot, path: &Path) -> bool {
    snapshot
        .resources
        .iter()
        .flat_map(|resource| &resource.sources)
        .any(|source| {
            Path::new(&source.logical_path) == path || Path::new(&source.real_path) == path
        })
}

/// Returns whether either recorded path still resolves to a file or directory.
///
/// Symbolic links are followed: a link whose target was deleted is missing, exactly like a
/// deleted copy. Errors other than `NotFound` (for example permissions) are inconclusive and keep
/// the source present rather than marking it missing on weak evidence.
fn source_path_exists(source: &NativeSourceRef) -> bool {
    [source.real_path.as_str(), source.logical_path.as_str()]
        .into_iter()
        .any(|path| match fs::metadata(path) {
            Ok(metadata) => metadata.is_dir() || metadata.is_file(),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        })
}

fn source_is_active(source: &NativeSourceRef, environment: &HarnessEnvironment) -> bool {
    if source.scope != domain::resource::Scope::User {
        return true;
    }
    environment
        .user_discovery_roots(source.harness)
        .iter()
        .any(|root| {
            path_belongs_to_root(Path::new(&source.real_path), root)
                || path_belongs_to_root(Path::new(&source.logical_path), root)
        })
}

/// Returns whether `path` lies strictly below `root`, textually or after canonicalizing both.
///
/// Unlike `harnesses::filesystem::inspection::path_belongs_to_root`, this resolves the path's
/// final component too: a recorded Source whose symlink leaf points into a user discovery root
/// is still active there, even when the link itself lives elsewhere.
fn path_belongs_to_root(path: &Path, root: &Path) -> bool {
    if path != root && path.starts_with(root) {
        return true;
    }
    match (path.canonicalize(), root.canonicalize()) {
        (Ok(path), Ok(root)) => path != root && path.starts_with(root),
        _ => false,
    }
}

#[cfg(all(test, unix))]
mod observation_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn source_paths_count_as_present_only_when_their_links_resolve()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let target = home.path().join("target");
        fs::create_dir_all(&target)?;
        let link = home.path().join("link");
        std::os::unix::fs::symlink(&target, &link)?;
        let link = link.to_string_lossy().into_owned();
        let source = NativeSourceRef {
            id: "linked".into(),
            harness: HarnessId::Cursor,
            scope: domain::resource::Scope::User,
            project_id: None,
            logical_path: link.clone(),
            real_path: link,
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: "sha256:baseline".into(),
            delivered_bundle_digest: None,
            status: SourceStatus::InSync,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        };
        assert!(source_path_exists(&source));
        fs::remove_dir_all(&target)?;
        assert!(!source_path_exists(&source));
        Ok(())
    }

    #[test]
    fn inaccessible_contents_retain_blocked_observations_until_verified()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        let root = home.path().join(".cursor/skills/retained");
        fs::create_dir_all(&root)?;
        let entrypoint = root.join("SKILL.md");
        fs::write(
            &entrypoint,
            "---\nname: retained\ndescription: fixture\n---\nOriginal\n",
        )?;
        let sibling = home.path().join(".cursor/skills/sibling/SKILL.md");
        fs::create_dir_all(sibling.parent().ok_or("sibling has a folder")?)?;
        fs::write(
            &sibling,
            "---\nname: sibling\ndescription: fixture\n---\nOriginal\n",
        )?;
        let snapshot: LibrarySnapshot = serde_json::from_value(serde_json::json!({
            "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
            "resources": [], "projects": [], "targets": [], "installations": [], "history": [], "harnesses": []
        }))?;
        let mut inventory = SourceInventory::default();
        let previous =
            inventory.refresh(&snapshot, &environment, &SourceRefreshRequest::full_scan())?;
        let permissions = fs::metadata(&entrypoint)?.permissions();
        fs::set_permissions(&entrypoint, fs::Permissions::from_mode(0o000))?;
        fs::write(
            &sibling,
            "---\nname: sibling\ndescription: fixture\n---\nEdited\n",
        )?;
        let unavailable =
            inventory.refresh(&snapshot, &environment, &SourceRefreshRequest::full_scan());
        fs::set_permissions(&entrypoint, permissions)?;
        let unavailable = unavailable?;
        let named = |scan: &DiscoveryScan, name: &str| {
            scan.candidates
                .iter()
                .find(|candidate| candidate.item.name == name)
                .cloned()
        };
        // Only the unreadable bundle keeps its last reading; its sibling is read afresh.
        assert_eq!(unavailable.candidates.len(), 2);
        let retained = named(&unavailable, "retained").ok_or("retained is kept")?;
        let previous_retained = named(&previous, "retained").ok_or("retained was read")?;
        assert_eq!(retained.files, previous_retained.files);
        assert_eq!(retained.item.status, DiscoveryStatus::Blocked);
        let fresh = named(&unavailable, "sibling").ok_or("sibling is read")?;
        assert_ne!(
            fresh.files,
            named(&previous, "sibling").ok_or("sibling was read")?.files
        );
        assert_ne!(fresh.item.status, DiscoveryStatus::Blocked);
        assert_eq!(
            unavailable
                .report
                .diagnostics
                .iter()
                .map(|diagnostic| (&diagnostic.kind, diagnostic.path.as_deref()))
                .collect::<Vec<_>>(),
            [(
                &DiscoveryDiagnosticKind::UnreadableBundle,
                Some(root.as_path())
            )]
        );
        fs::write(
            &sibling,
            "---\nname: sibling\ndescription: fixture\n---\nOriginal\n",
        )?;
        let restored =
            inventory.refresh(&snapshot, &environment, &SourceRefreshRequest::full_scan())?;
        assert_eq!(restored.candidates, previous.candidates);
        let mut oversized = restored;
        oversized.candidates = vec![oversized.candidates[0].clone(); 10_001];
        inventory.scans.insert(HarnessId::Cursor, oversized);
        inventory.enforce_cache_budget();
        assert!(inventory.cache_limit_exceeded);
        assert!(inventory.scans.is_empty());
        Ok(())
    }
}
