//! What Setup would do with the chosen harnesses, worked out before anything is written.
//!
//! The same
//! adoption and the same install plans run on a throwaway copy of the Library, whose backend
//! refuses every write to a harness folder.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use domain::discovery::{DiscoveryCandidate, DiscoveryStatus};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, ResourceSlug};
use domain::resource::{ResourceKind, Scope, slugify};
use engine::commands::{CommandResult, LibraryCommand};
use engine::coordinator::LibraryCoordinator;
use engine::mutations::LibraryMutation;
use engine::read_models::{ResourceDetail, TakenCopyReason};
use engine::revision_changes::{compare_revisions, upstream_revision_files};
use engine::setup::{
    SetupFile, SetupOutcome, SetupPreview, SetupQuestion, SetupSkipped, SetupVersion,
};
use harnesses::configuration::HarnessConfiguration;
use harnesses::inventory::HarnessEnvironment;
use library_backend::SqliteLibraryBackend;

const ADOPTION_BATCH: usize = 512;
const READ_BATCH: usize = 256;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SetupPreviewError(String);

impl SetupPreviewError {
    fn new(error: impl std::fmt::Display) -> Self {
        Self(error.to_string())
    }
}

/// One place a harness keeps an item: what is there now.
struct FoundCopy {
    kind: ResourceKind,
    slug: String,
    name: String,
    fingerprint: String,
    harnesses: BTreeSet<HarnessId>,
}

/// Reads the harness folders and `library`, and writes to neither.
pub fn preview_setup(
    library: &Path,
    environment: &HarnessEnvironment,
    chosen: &[HarnessId],
) -> Result<SetupPreview, SetupPreviewError> {
    let scratch = storage::scratch_library::ScratchLibrary::of(library, &std::env::temp_dir())
        .map_err(SetupPreviewError::new)?;
    let configuration = HarnessConfiguration::new(true, chosen.iter().copied());
    let active = configuration.active_harnesses(environment);
    let preview = Preview {
        coordinator: LibraryCoordinator::new(
            engine::ids::LibraryId::from_u128(0),
            SqliteLibraryBackend::with_harness_configuration(
                scratch.path(),
                environment.clone(),
                configuration,
            )
            .for_preview(),
            engine::config::CoordinatorConfig::default(),
        ),
        active,
        environment: environment.clone(),
    };
    let candidates = preview.adopt(environment)?;
    preview.deliver(&found_copies(&candidates, environment, &preview.active))
}

struct Preview {
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
    active: Vec<HarnessId>,
    environment: HarnessEnvironment,
}

impl Preview {
    fn execute(
        &self,
        command: impl FnOnce(engine::ids::Generation) -> LibraryCommand,
    ) -> Result<CommandResult, SetupPreviewError> {
        let generation = self
            .coordinator
            .current_generation()
            .map_err(SetupPreviewError::new)?;
        self.coordinator
            .execute(command(generation))
            .map_err(SetupPreviewError::new)
    }

    /// Takes in what the chosen harnesses have, as confirming Setup does.
    fn adopt(
        &self,
        environment: &HarnessEnvironment,
    ) -> Result<Vec<DiscoveryCandidate>, SetupPreviewError> {
        self.execute(|generation| LibraryCommand::ObservePlugins { generation })?;
        let CommandResult::SourceRefresh { result, .. } =
            self.execute(|generation| LibraryCommand::ObserveSources {
                generation,
                request: engine::library_runtime::SourceRefreshRequest::full_scan(),
            })?
        else {
            return Err(SetupPreviewError::new("the harness folders were not read"));
        };
        let candidates = result
            .candidates
            .into_iter()
            .map(|candidate| candidate.candidate)
            .collect::<Vec<_>>();
        let new = candidates
            .iter()
            .filter(|candidate| {
                !matches!(
                    candidate.item.status,
                    DiscoveryStatus::Adopted | DiscoveryStatus::Superseded
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        for batch in new.chunks(ADOPTION_BATCH) {
            self.execute(|generation| LibraryCommand::Mutate {
                generation,
                mutation: LibraryMutation::AdoptNativeResources {
                    candidates: batch.to_vec().into_boxed_slice(),
                },
            })?;
        }
        if crate::preferences::adoption_settings(environment.home_dir()).adopt {
            while let CommandResult::PluginsAdopted { pass } =
                self.execute(|generation| LibraryCommand::AdoptHarnessPlugins {
                    generation,
                    update: false,
                })?
                && pass.remaining
            {}
        }
        // The next check finds which of the items just taken in are Kitling's own copies, and
        // they leave the Library. Nothing is scanned again.
        self.execute(|generation| LibraryCommand::ObserveSources {
            generation,
            request: engine::library_runtime::SourceRefreshRequest::default(),
        })?;
        Ok(candidates)
    }

    fn deliver(
        &self,
        found: &BTreeMap<String, FoundCopy>,
    ) -> Result<SetupPreview, SetupPreviewError> {
        let mut files = found
            .iter()
            .map(|(path, copy)| {
                (
                    path.clone(),
                    SetupFile {
                        harnesses: copy.harnesses.iter().copied().collect(),
                        kind: copy.kind,
                        name: copy.name.clone(),
                        path: path.clone(),
                        outcome: SetupOutcome::Kept,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let details = self.details()?;
        let mut names = details
            .iter()
            .map(|detail| detail.resource.slug.to_string())
            .collect::<BTreeSet<_>>();
        let mut questions = Vec::new();
        let mut skipped = Vec::new();
        for detail in &details {
            let held = self.plan(detail, &mut files)?;
            questions.extend(question(
                detail,
                &held,
                found,
                &mut names,
                &self.environment,
            ));
            skipped.extend(self.skipped(detail, &files));
        }
        questions.sort_by(|left, right| left.slug.cmp(&right.slug));
        skipped.sort_by(|left, right| {
            (left.harness, left.kind.wire_value(), &left.name).cmp(&(
                right.harness,
                right.kind.wire_value(),
                &right.name,
            ))
        });
        Ok(SetupPreview {
            files: files.into_values().collect(),
            questions,
            skipped,
            library_items: details.iter().filter(|detail| is_listed(detail)).count(),
        })
    }

    /// The chosen harnesses with no place for `detail`'s kind, which don't load it from another
    /// harness's folder either. Instructions are each harness's own, so none is skipped.
    fn skipped(
        &self,
        detail: &ResourceDetail,
        files: &BTreeMap<String, SetupFile>,
    ) -> Vec<SetupSkipped> {
        let (kind, name) = (detail.resource.kind, &detail.resource.name);
        if kind == ResourceKind::Instruction || detail.off {
            return Vec::new();
        }
        let loaded_by = files
            .values()
            .filter(|file| file.kind == kind && file.name == *name)
            .flat_map(|file| &file.harnesses)
            .collect::<BTreeSet<_>>();
        // Only what is in a harness's user folder is Setup's to carry over.
        if loaded_by.is_empty() {
            return Vec::new();
        }
        self.active
            .iter()
            .filter(|harness| {
                !loaded_by.contains(harness)
                    && !detail.targets.iter().any(|target| {
                        target.harness == **harness
                            && target.scope == Scope::User
                            && target.supports_kind(kind)
                    })
            })
            .map(|harness| SetupSkipped {
                harness: *harness,
                kind,
                name: name.clone(),
            })
            .collect()
    }

    fn details(&self) -> Result<Vec<ResourceDetail>, SetupPreviewError> {
        let mut details = Vec::new();
        let mut after = None::<ResourceId>;
        loop {
            let CommandResult::ResourceIds { resource_ids } =
                self.execute(|generation| LibraryCommand::ReadResourceIds {
                    generation,
                    after: after.clone(),
                    limit: READ_BATCH,
                })?
            else {
                return Err(SetupPreviewError::new("the items were not read"));
            };
            for resource_id in &resource_ids {
                if let CommandResult::Resource { detail } =
                    self.execute(|generation| LibraryCommand::ReadResource {
                        generation,
                        resource_id: resource_id.clone(),
                    })?
                {
                    details.push(*detail);
                }
            }
            if resource_ids.len() < READ_BATCH {
                return Ok(details);
            }
            after = resource_ids.into_iter().next_back();
        }
    }

    /// Adds what delivering `detail` writes to `files`; returns the person's own files its name
    /// is held by.
    fn plan(
        &self,
        detail: &ResourceDetail,
        files: &mut BTreeMap<String, SetupFile>,
    ) -> Result<Vec<String>, SetupPreviewError> {
        let mut held = Vec::new();
        if detail.permissions_unreadable {
            return Ok(held);
        }
        for path in self.differing_own_copies(detail)? {
            if let Some(file) = files.get_mut(&path) {
                file.outcome = SetupOutcome::Waits;
            }
            held.push(path);
        }
        let targets: Arc<[_]> = detail.targets.as_slice().into();
        for target in
            crate::execution::harness_reconciliation::first_delivery_targets(detail, &self.active)
        {
            let kind = detail.resource.kind;
            if target.scope != Scope::User
                || (kind != ResourceKind::Instruction
                    && detail
                        .own_copy_targets
                        .iter()
                        .any(|own| own.as_str() == target.id.as_str()))
            {
                continue;
            }
            let generation = self
                .coordinator
                .current_generation()
                .map_err(SetupPreviewError::new)?;
            let planned = self
                .coordinator
                .execute(LibraryCommand::PrepareInstallPlan {
                    generation,
                    resource_id: detail.resource.id.clone(),
                    target_id: target.id.to_string(),
                    expected_target_root: target.install_root(kind).to_string_lossy().into_owned(),
                    precondition: detail.precondition(),
                    targets: Some(Arc::clone(&targets)),
                });
            let (path, outcome) = match planned {
                Ok(CommandResult::TargetInstallPlan { plan }) => {
                    let Some(path) = delivered_at(&plan, detail, &target) else {
                        continue;
                    };
                    if plan.hold.is_some() {
                        (path, SetupOutcome::Waits)
                    } else if !plan.needs_automatic_delivery(&detail.resource) {
                        continue;
                    } else if std::fs::symlink_metadata(&path).is_ok() {
                        (path, SetupOutcome::Kept)
                    } else {
                        (path, SetupOutcome::Added)
                    }
                }
                Err(error) => match crate::execution::harness_reconciliation::name_taken_at(&error)
                {
                    Some(path) => (path.to_string_lossy().into_owned(), SetupOutcome::Waits),
                    // The real delivery leaves this one alone, too.
                    None => continue,
                },
                Ok(_) => continue,
            };
            let path = library_backend::artifact_path(&path);
            if outcome == SetupOutcome::Waits {
                held.push(path.clone());
            }
            let file = files.entry(path.clone()).or_insert_with(|| SetupFile {
                harnesses: Vec::new(),
                kind,
                name: detail.resource.name.clone(),
                path,
                outcome,
            });
            if !file.harnesses.contains(&target.harness) {
                file.harnesses.push(target.harness);
            }
            if outcome == SetupOutcome::Waits {
                file.outcome = outcome;
            }
        }
        Ok(held)
    }
}

impl Preview {
    /// The person's own copies of `detail` that hold another version, in folders Kitling doesn't
    /// deliver into.
    fn differing_own_copies(
        &self,
        detail: &ResourceDetail,
    ) -> Result<Vec<String>, SetupPreviewError> {
        if detail.own_copy_targets.is_empty() {
            return Ok(Vec::new());
        }
        let CommandResult::Resource { detail } =
            self.execute(|generation| LibraryCommand::ReadResourceReview {
                generation,
                resource_id: detail.resource.id.clone(),
            })?
        else {
            return Err(SetupPreviewError::new("the item was not read"));
        };
        Ok(detail
            .taken_copies
            .iter()
            .filter(|copy| {
                matches!(copy.reason, TakenCopyReason::NameTaken { .. })
                    && copy
                        .target_ids
                        .iter()
                        .any(|id| detail.own_copy_targets.contains(id))
            })
            .map(|copy| library_backend::artifact_path(&copy.path))
            .collect())
    }
}

fn delivered_at(
    plan: &engine::target_application::TargetInstallPlan,
    detail: &ResourceDetail,
    target: &domain::installation::HarnessTarget,
) -> Option<String> {
    plan.plan
        .shared_source
        .as_ref()
        .map(|shared| shared.artifact_path.clone())
        .or_else(|| {
            harnesses::catalog::delivery_path(&detail.resource, target)
                .map(|path| path.to_string_lossy().into_owned())
        })
        .or_else(|| plan.plan.changes.first().map(|change| change.path.clone()))
}

/// The person's own user files, by path.
fn found_copies(
    candidates: &[DiscoveryCandidate],
    environment: &HarnessEnvironment,
    active: &[HarnessId],
) -> BTreeMap<String, FoundCopy> {
    let managed = environment.harness_managed_folders();
    let mut found = BTreeMap::<String, FoundCopy>::new();
    for candidate in candidates {
        for location in candidate.item.locations.iter().filter(|location| {
            location.scope == Scope::User
                && active.contains(&location.harness)
                && !managed.holds(Path::new(&location.real_path))
        }) {
            found
                .entry(library_backend::artifact_path(&location.logical_path))
                .or_insert_with(|| FoundCopy {
                    kind: candidate.item.kind,
                    slug: slugify(&candidate.item.name).to_string(),
                    name: candidate.item.name.clone(),
                    fingerprint: candidate.item.fingerprint.clone(),
                    harnesses: BTreeSet::new(),
                })
                .harnesses
                .insert(location.harness);
        }
    }
    found
}

/// The question `held` raises: the person's files the item was adopted from, with other content
/// than the version adoption picked. A folder of the same name that is another item's (a command
/// in the shape of a skill) is no version of this one.
fn question(
    detail: &ResourceDetail,
    held: &[String],
    found: &BTreeMap<String, FoundCopy>,
    names: &mut BTreeSet<String>,
    environment: &HarnessEnvironment,
) -> Option<SetupQuestion> {
    let resource = &detail.resource;
    if resource.kind == ResourceKind::Instruction {
        return None;
    }
    let is_version = |path: &str, copy: &FoundCopy| {
        copy.kind == resource.kind
            && copy.slug == resource.slug.as_str()
            && library_backend::tracked_source(resource, path).is_some()
    };
    let mut others = BTreeMap::<&str, SetupVersion>::new();
    for path in held {
        let Some(copy) = found.get(path).filter(|copy| is_version(path, copy)) else {
            continue;
        };
        if let Some(version) = others.get_mut(copy.fingerprint.as_str()) {
            if !version.paths.contains(path) {
                version.add(path, copy);
            }
            continue;
        }
        let first = *copy.harnesses.first()?;
        let slug = free_name(resource.slug.as_str(), first, names)?;
        let mut version = SetupVersion {
            harnesses: Vec::new(),
            paths: Vec::new(),
            slug,
            edited_at_ms: None,
            changes: None,
        };
        version.add(path, copy);
        others.insert(&copy.fingerprint, version);
    }
    if others.is_empty() {
        return None;
    }
    let mut picked = SetupVersion {
        harnesses: Vec::new(),
        paths: Vec::new(),
        slug: resource.slug.clone(),
        edited_at_ms: None,
        changes: None,
    };
    for (path, copy) in found.iter().filter(|(path, copy)| {
        is_version(path, copy) && !others.contains_key(copy.fingerprint.as_str())
    }) {
        picked.add(path, copy);
    }
    let mut versions = vec![picked];
    let mut others = others.into_values().collect::<Vec<_>>();
    others.sort_by(|left, right| left.paths.cmp(&right.paths));
    versions.extend(others);
    let first = versions[0].paths.first().and_then(|path| copy_files(path));
    for (index, version) in versions.iter_mut().enumerate() {
        version.edited_at_ms = version
            .paths
            .iter()
            .filter_map(|path| edited_at(path))
            .max();
        if index > 0
            && let Some(first) = &first
            && let Some(files) = version.paths.first().and_then(|path| copy_files(path))
            && let Ok(resource_id) = ResourceId::try_new(resource.id.to_string())
        {
            version.changes = Some(compare_revisions(
                resource_id,
                None,
                None,
                first,
                &files,
                None,
            ));
        }
    }
    let suggested = suggested(&versions, |version| {
        !version.paths.is_empty()
            && version.paths.iter().all(|path| {
                harnesses::kitling_plugin::is_in_kitling_folder(environment, Path::new(path))
            })
    });
    Some(SetupQuestion {
        kind: resource.kind,
        slug: resource.slug.clone(),
        versions,
        suggested,
    })
}

/// Whether the Library counts `detail` among its items. Instructions that hold in every project
/// have their own page, and Setup adds the ones without a project everywhere.
fn is_listed(detail: &ResourceDetail) -> bool {
    detail.resource.kind != ResourceKind::Instruction
        || (!detail.resource.sources.is_empty()
            && detail
                .resource
                .sources
                .iter()
                .all(|source| source.scope == Scope::Project))
}

/// The version edited last; the first of those with the same time, or with none known. One only
/// an earlier Kitling's folder has (`is_kitlings`) comes last: that Kitling wrote it, and the
/// person's harnesses have had newer ones since.
fn suggested(versions: &[SetupVersion], is_kitlings: impl Fn(&SetupVersion) -> bool) -> usize {
    versions
        .iter()
        .enumerate()
        .max_by_key(|(index, version)| {
            (
                !is_kitlings(version),
                version.edited_at_ms,
                std::cmp::Reverse(*index),
            )
        })
        .map_or(0, |(index, _)| index)
}

/// The files of the copy at `path` to compare. One file has one name, whatever each harness
/// calls it.
fn copy_files(path: &str) -> Option<Vec<engine::read_models::RevisionFile>> {
    let path = Path::new(path);
    let single = path.is_file();
    let files = harnesses::folder_import::read_copy(path)
        .ok()?
        .into_iter()
        .filter(|file| !harnesses::leftovers::is_leftover(Path::new(&file.manifest.relative_path)))
        .map(|file| domain::upstream::UpstreamFile {
            path: if single {
                "Instructions".to_owned()
            } else {
                file.manifest.relative_path
            },
            content: file.content,
            executable: file.manifest.executable,
        })
        .collect();
    Some(upstream_revision_files(files))
}

/// When a file of the copy at `path` was last changed.
fn edited_at(path: &str) -> Option<i64> {
    let copy = Path::new(path);
    let modified = |file: &Path| {
        let since = std::fs::metadata(file)
            .ok()?
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        i64::try_from(since.as_millis()).ok()
    };
    if copy.is_file() {
        return modified(copy);
    }
    harnesses::folder_import::read_copy(copy)
        .ok()?
        .iter()
        .map(|file| Path::new(&file.manifest.relative_path))
        .filter(|relative| !harnesses::leftovers::is_leftover(relative))
        .filter_map(|relative| modified(&copy.join(relative)))
        .max()
}

trait AddCopy {
    fn add(&mut self, path: &str, copy: &FoundCopy);
}

impl AddCopy for SetupVersion {
    fn add(&mut self, path: &str, copy: &FoundCopy) {
        self.paths.push(path.to_owned());
        for harness in &copy.harnesses {
            if !self.harnesses.contains(harness) {
                self.harnesses.push(*harness);
            }
        }
    }
}

/// `deploy-codex`, or the next one free.
fn free_name(slug: &str, harness: HarnessId, names: &mut BTreeSet<String>) -> Option<ResourceSlug> {
    let longer = format!("{slug}-{}", harness.wire_value());
    let name = std::iter::once(longer.clone())
        .chain((2..100).map(|number| format!("{longer}-{number}")))
        .find(|name| !names.contains(name))?;
    names.insert(name.clone());
    ResourceSlug::try_new(name).ok()
}
