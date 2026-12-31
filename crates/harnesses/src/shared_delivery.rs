//! Shared physical-source delivery for compatible native Harness aliases.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use domain::{
    installation::{HarnessTarget, InstallPlan, InstallationReceipt, SharedSourceDelivery},
    resource::{NativeSourceRef, Resource, ResourceKind},
};
use engine::canonical_bundle::CanonicalBundle;

use crate::catalog::{
    TargetArtifact, TargetArtifactFile, keep_as_found, render_shared_skill,
    render_shared_source_skill,
};
use crate::filesystem::{
    artifact_files::{canonicalize_parent_preserving_leaf, reject_non_files, validate_shape},
    confinement::{validate_confined_absolute, validate_root},
    inspect_artifact,
    inspection::path_belongs_to_root,
    journal::{inspect_transaction, journal_paths},
    recover_interrupted_apply, validate_symlink_alias,
};
use crate::workflow::{
    desired_entries, installation_from_entries, plan_rendered_install, planned_target_fingerprint,
};
use crate::{
    error::{HarnessError, Result},
    fingerprint::{TargetArtifactEntry, target_fingerprint},
    inventory::{HarnessEnvironment, source_matches_target, target_discovery_roots},
    workflow::TargetObservation,
};

const MAX_SHARED_SOURCES: usize = 1_000;

#[derive(Clone, Debug, Eq, PartialEq)]
struct SharedDeliveryContext {
    pub rendered: TargetArtifact,
    pub root: PathBuf,
    pub artifact: PathBuf,
    pub current: Vec<TargetArtifactEntry>,
}

pub fn plan_shared_install(
    environment: &HarnessEnvironment,
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    shared_source: &SharedSourceDelivery,
    existing: Option<&InstallationReceipt>,
) -> Result<InstallPlan> {
    validate_existing_receipt(resource, target, shared_source, existing)?;
    let context =
        resolve_shared_artifact(environment, resource, bundle, target, shared_source, false)?;
    validate_shared_baseline(resource, shared_source, &context, existing)?;
    plan_rendered_install(
        resource,
        target,
        &context.rendered,
        existing,
        Some(shared_source.clone()),
    )
}

pub fn apply_shared_install(
    environment: &HarnessEnvironment,
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
    existing: Option<&InstallationReceipt>,
    installed_at: &str,
) -> Result<InstallationReceipt> {
    if plan.resource_id != resource.id
        || plan.target_id != target.id
        || plan.harness != target.harness
    {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let Some(shared_source) = plan.shared_source.as_ref() else {
        return Err(HarnessError::RenderedResourceChanged);
    };
    validate_existing_receipt(resource, target, shared_source, existing)?;
    let context =
        resolve_shared_artifact(environment, resource, bundle, target, shared_source, false)?;
    crate::project_ownership::refuse_committed_files(resource, &context.artifact)?;
    validate_shared_baseline(resource, shared_source, &context, existing)?;
    let desired = desired_entries(&context.artifact, &context.rendered)?;
    let desired_fingerprint = target_fingerprint(&desired);
    if planned_target_fingerprint(plan) != desired_fingerprint {
        return Err(HarnessError::RenderedResourceChanged);
    }
    if target_fingerprint(&context.current) != plan.expected_target_fingerprint {
        return Err(HarnessError::TargetChanged(context.artifact));
    }

    let installed = if plan.changes.is_empty() {
        context.current
    } else {
        if target_fingerprint(&context.current) != desired_fingerprint {
            crate::project_ownership::refuse_committed_modification(resource, &context.artifact)?;
        }
        crate::filesystem::atomic_replace::apply_rendered(
            &context.root,
            &context.artifact,
            &context.rendered,
            &context.current,
        )?
    };
    if target_fingerprint(&installed) != desired_fingerprint {
        return Err(HarnessError::RenderedResourceChanged);
    }

    let fresh =
        resolve_shared_artifact(environment, resource, bundle, target, shared_source, false)?;
    if target_fingerprint(&fresh.current) != desired_fingerprint {
        return Err(HarnessError::TargetChanged(fresh.artifact));
    }
    installation_from_entries(
        resource,
        target,
        &fresh.rendered,
        &desired,
        &fresh.current,
        desired_fingerprint,
        existing,
        installed_at,
    )
}

pub fn shared_delivery_files(
    environment: &HarnessEnvironment,
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
) -> Result<Vec<TargetArtifactFile>> {
    if plan.resource_id != resource.id
        || plan.target_id != target.id
        || plan.harness != target.harness
    {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let Some(shared_source) = plan.shared_source.as_ref() else {
        return Err(HarnessError::RenderedResourceChanged);
    };
    let context =
        resolve_shared_artifact(environment, resource, bundle, target, shared_source, false)?;
    let desired = desired_entries(&context.artifact, &context.rendered)?;
    let desired_fingerprint = target_fingerprint(&desired);
    if planned_target_fingerprint(plan) != desired_fingerprint {
        return Err(HarnessError::RenderedResourceChanged);
    }
    if target_fingerprint(&context.current) != desired_fingerprint {
        return Err(HarnessError::TargetChanged(context.artifact));
    }
    Ok(context.rendered.files)
}

pub fn inspect_shared_install_plan(
    environment: &HarnessEnvironment,
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
) -> Result<TargetObservation> {
    if plan.resource_id != resource.id
        || plan.target_id != target.id
        || plan.harness != target.harness
    {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let Some(shared_source) = plan.shared_source.as_ref() else {
        return Err(HarnessError::RenderedResourceChanged);
    };
    let context =
        resolve_shared_artifact(environment, resource, bundle, target, shared_source, true)?;
    let desired = desired_entries(&context.artifact, &context.rendered)?;
    let desired_fp = target_fingerprint(&desired);
    if desired_fp != planned_target_fingerprint(plan) {
        return Err(HarnessError::RenderedResourceChanged);
    }
    Ok(if context.current.is_empty() {
        TargetObservation::Missing
    } else if target_fingerprint(&context.current) == desired_fp {
        TargetObservation::InSync
    } else {
        TargetObservation::Modified
    })
}

pub fn inspect_shared_install_recovery(
    environment: &HarnessEnvironment,
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
) -> Result<crate::filesystem::JournalInspection> {
    if plan.resource_id != resource.id
        || plan.target_id != target.id
        || plan.harness != target.harness
    {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let Some(shared_source) = plan.shared_source.as_ref() else {
        return Err(HarnessError::RenderedResourceChanged);
    };
    let context =
        resolve_shared_artifact(environment, resource, bundle, target, shared_source, true)?;
    let desired = desired_entries(&context.artifact, &context.rendered)?;
    inspect_transaction(
        &context.root,
        &context.artifact,
        &plan.expected_target_fingerprint,
        &target_fingerprint(&desired),
    )
}

pub fn resolve_shared_install_recovery(
    environment: &HarnessEnvironment,
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
    recovery_plan: crate::filesystem::JournalRecoveryPlan,
) -> Result<()> {
    if plan.resource_id != resource.id
        || plan.target_id != target.id
        || plan.harness != target.harness
    {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let Some(shared_source) = plan.shared_source.as_ref() else {
        return Err(HarnessError::RenderedResourceChanged);
    };
    let context =
        resolve_shared_artifact(environment, resource, bundle, target, shared_source, true)?;
    let desired = desired_entries(&context.artifact, &context.rendered)?;
    crate::filesystem::resolve_transaction(
        &context.root,
        &context.artifact,
        &plan.expected_target_fingerprint,
        &target_fingerprint(&desired),
        recovery_plan,
    )
}

pub fn recover_shared_install_transactions(
    environment: &HarnessEnvironment,
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
) -> Result<Option<usize>> {
    let Some(shared_source) = inferred_shared_delivery(environment, resource, target) else {
        return Ok(None);
    };
    let context =
        resolve_shared_artifact(environment, resource, bundle, target, &shared_source, true)?;
    let journals = journal_paths(&context.artifact)?;
    if journals.len() > 1 {
        let parent = context
            .artifact
            .parent()
            .ok_or_else(|| HarnessError::TargetShape(context.artifact.clone()))?;
        return Err(HarnessError::TransactionSidecarExists(parent.to_path_buf()));
    }
    if let Some(journal) = journals.first() {
        recover_interrupted_apply(&context.root, journal)?;
        Ok(Some(1))
    } else {
        Ok(Some(0))
    }
}

fn resolve_shared_artifact(
    environment: &HarnessEnvironment,
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    shared_source: &SharedSourceDelivery,
    allow_missing: bool,
) -> Result<SharedDeliveryContext> {
    if resource.kind != ResourceKind::Skill {
        return Err(HarnessError::UnsupportedResourceKind {
            harness: crate::spec::display_name(target.harness).to_owned(),
            kind: format!("{:?}", resource.kind),
        });
    }
    if !target.available || !target.supports_kind(resource.kind) {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    if shared_source.sources.is_empty() || shared_source.sources.len() > MAX_SHARED_SOURCES {
        return Err(HarnessError::RenderedResourceChanged);
    }

    let root = PathBuf::from(&shared_source.root_path);
    let artifact = PathBuf::from(&shared_source.artifact_path);
    if !root.is_absolute() || !artifact.is_absolute() || artifact.parent() != Some(root.as_path()) {
        return Err(HarnessError::InvalidRoot(root));
    }
    validate_root(&root)?;
    validate_confined_absolute(&root, &artifact)?;
    // A Project Target's shared folder is checked before anything is written there.
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, &artifact)?;
    let mut harnesses = vec![target.harness];
    for source in resource.sources.iter().filter(|source| {
        shared_source
            .sources
            .iter()
            .any(|identity| identity.source_id == source.id)
    }) {
        if !harnesses.contains(&source.harness) {
            harnesses.push(source.harness);
        }
    }
    // A folder under the delivered name is one Kitling delivered (an earlier Library's, say), and
    // harnesses need the `name` inside to match it.
    let has_delivered_name = artifact.file_name().is_some_and(|name| {
        name == crate::delivered_name::delivered_name(resource, target).as_str()
    });
    let render_in_place = if has_delivered_name {
        render_shared_skill
    } else {
        render_shared_source_skill
    };
    let rendered = render_in_place(
        resource,
        bundle,
        target,
        &harnesses,
        &shared_source.artifact_path,
    )?;
    let relative = artifact
        .strip_prefix(&root)
        .map_err(|_| HarnessError::PathEscapesRoot {
            root: root.clone(),
            path: artifact.clone(),
        })?;
    let relative = relative
        .to_str()
        .ok_or_else(|| HarnessError::UnsafeRelativePath(relative.to_string_lossy().into_owned()))?;
    let relative = crate::filesystem::confinement::safe_relative(relative)?;
    let mut rendered = rendered;
    rendered.root_path = root.to_string_lossy().into_owned();
    rendered.artifact_relative_path = relative.to_string_lossy().into_owned();

    validate_shared_sources(
        environment,
        resource,
        target,
        shared_source,
        &artifact,
        allow_missing,
    )?;
    validate_shape(&artifact, rendered.directory)?;
    let current = inspect_artifact(&root, &artifact)?;
    reject_non_files(&current)?;
    keep_as_found(&mut rendered, resource, target, bundle, &artifact, &current);
    Ok(SharedDeliveryContext {
        rendered,
        root,
        artifact,
        current,
    })
}

fn validate_shared_sources(
    environment: &HarnessEnvironment,
    resource: &Resource,
    target: &HarnessTarget,
    shared_source: &SharedSourceDelivery,
    artifact: &Path,
    allow_missing: bool,
) -> Result<()> {
    let mut source_ids = HashSet::new();
    let expected_source_ids = resource
        .sources
        .iter()
        .filter(|source| {
            source.status != domain::resource::SourceStatus::Missing
                && paths_equivalent(Path::new(&source.real_path), artifact)
        })
        .map(|source| source.id.as_str())
        .collect::<HashSet<_>>();
    if expected_source_ids.is_empty() {
        return Err(HarnessError::SourceChanged(artifact.to_path_buf()));
    }

    let mut target_match = false;
    for identity in &shared_source.sources {
        if !source_ids.insert(identity.source_id.as_str()) {
            return Err(HarnessError::RenderedResourceChanged);
        }
        let source = resource
            .sources
            .iter()
            .find(|source| source.id == identity.source_id)
            .ok_or_else(|| HarnessError::SourceChanged(PathBuf::from(&identity.logical_path)))?;
        if source.logical_path != identity.logical_path || source.real_path != identity.real_path {
            return Err(HarnessError::SourceChanged(PathBuf::from(
                &identity.logical_path,
            )));
        }
        target_match |= source_matches_target(environment, source, target, resource.kind);
        let logical = Path::new(&source.logical_path);
        let physical = Path::new(&source.real_path);
        if source.scope != target.scope || source.project_id != target.project_id {
            return Err(HarnessError::SourceChanged(logical.to_path_buf()));
        }
        let mut source_target = target.clone();
        source_target.harness = source.harness;
        let logical_roots = target_discovery_roots(environment, &source_target, resource.kind);
        let roots = approved_roots(environment, target, source, resource.kind);
        if !logical_roots
            .iter()
            .any(|root| path_belongs_to_root(logical, root))
            || !roots
                .iter()
                .any(|root| path_belongs_to_root(physical, root))
        {
            return Err(HarnessError::PathEscapesRoot {
                root: shared_source_root_hint(&roots, artifact),
                path: physical.to_path_buf(),
            });
        }
        if !paths_equivalent(physical, artifact) {
            return Err(HarnessError::SourceChanged(physical.to_path_buf()));
        }
        let physical_metadata = metadata_for_delivery(physical, allow_missing)?;
        if physical_metadata.is_some_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(HarnessError::SymbolicLink(physical.to_path_buf()));
        }
        let Some(alias_root) = logical_roots
            .iter()
            .find(|root| path_belongs_to_root(logical, root))
        else {
            return Err(HarnessError::PathEscapesRoot {
                root: shared_source_root_hint(&roots, artifact),
                path: logical.to_path_buf(),
            });
        };
        let logical_metadata = metadata_for_delivery(
            logical,
            allow_missing && paths_equivalent(logical, artifact),
        )?;
        if logical_metadata.is_some_and(|metadata| metadata.file_type().is_symlink()) {
            validate_symlink_alias(alias_root, logical, artifact)?;
        } else if !paths_equivalent(logical, artifact) {
            return Err(HarnessError::SourceChanged(logical.to_path_buf()));
        }
    }
    if source_ids != expected_source_ids {
        return Err(HarnessError::RenderedResourceChanged);
    }
    if !target_match {
        return Err(HarnessError::TargetUnavailable(format!(
            "shared native sources do not belong to target {}",
            target.id
        )));
    }
    Ok(())
}

fn metadata_for_delivery(path: &Path, allow_missing: bool) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(HarnessError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn approved_roots(
    environment: &HarnessEnvironment,
    target: &HarnessTarget,
    _source: &NativeSourceRef,
    kind: ResourceKind,
) -> Vec<PathBuf> {
    crate::inventory::supported_harnesses()
        .iter()
        .flat_map(|harness| {
            let mut compatible = target.clone();
            compatible.harness = *harness;
            target_discovery_roots(environment, &compatible, kind)
        })
        .collect()
}

fn validate_existing_receipt(
    resource: &Resource,
    target: &HarnessTarget,
    shared: &SharedSourceDelivery,
    existing: Option<&InstallationReceipt>,
) -> Result<()> {
    if existing.is_some_and(|receipt| {
        receipt.resource_id != resource.id
            || !crate::receipt_targets(receipt, target)
            || !paths_equivalent(
                Path::new(&receipt.artifact_root),
                Path::new(&shared.artifact_path),
            )
    }) {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    Ok(())
}

fn validate_shared_baseline(
    resource: &Resource,
    shared: &SharedSourceDelivery,
    context: &SharedDeliveryContext,
    existing: Option<&InstallationReceipt>,
) -> Result<()> {
    let desired = desired_entries(&context.artifact, &context.rendered)?;
    if target_fingerprint(&context.current) == target_fingerprint(&desired) {
        return Ok(());
    }
    let manifest = context
        .current
        .iter()
        .map(|entry| {
            let relative = Path::new(&entry.path)
                .strip_prefix(&context.artifact)
                .map_err(|_| HarnessError::SourceChanged(context.artifact.clone()))?;
            Ok(domain::resource::ResourceFile {
                relative_path: relative.to_string_lossy().into_owned(),
                digest: entry.digest.clone(),
                size: entry.size,
                executable: entry.executable,
                media_type: String::new(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if existing.is_some_and(|receipt| receipt.digest == target_fingerprint(&context.current)) {
        return Ok(());
    }
    if resource
        .sources
        .iter()
        .filter(|source| {
            shared
                .sources
                .iter()
                .any(|identity| identity.source_id == source.id)
        })
        .any(|source| {
            !domain::bundle_digest::bundle_digest_matches(&source.adopted_digest, &manifest)
        })
    {
        return Err(HarnessError::SourceChanged(context.artifact.clone()));
    }
    Ok(())
}

fn paths_equivalent(left: &Path, right: &Path) -> bool {
    left == right
        || match (
            canonicalize_parent_preserving_leaf(left),
            canonicalize_parent_preserving_leaf(right),
        ) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

fn shared_source_root_hint(roots: &[PathBuf], artifact: &Path) -> PathBuf {
    roots
        .iter()
        .find(|root| path_belongs_to_root(artifact, root))
        .cloned()
        .or_else(|| artifact.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| artifact.to_path_buf())
}

pub fn inferred_shared_delivery(
    environment: &HarnessEnvironment,
    resource: &Resource,
    target: &HarnessTarget,
) -> Option<SharedSourceDelivery> {
    if resource.kind != ResourceKind::Skill {
        return None;
    }
    // A source in the folder named for the slug comes first: an older Kitling left byte-equal
    // `<slug>-2` copies beside it, which must not become where the Skill is delivered.
    let matching = || {
        resource
            .sources
            .iter()
            .filter(|source| source_matches_target(environment, source, target, resource.kind))
    };
    let first = matching()
        .find(|source| {
            Path::new(&source.logical_path)
                .file_name()
                .is_some_and(|name| name == resource.slug.as_str())
        })
        .or_else(|| matching().next())?;
    let physical = Path::new(&first.real_path);
    let group = resource
        .sources
        .iter()
        .filter(|source| {
            source.status != domain::resource::SourceStatus::Missing
                && paths_equivalent(Path::new(&source.real_path), physical)
        })
        .collect::<Vec<_>>();
    if group.len() < 2 && paths_equivalent(Path::new(&first.logical_path), physical) {
        return None;
    }
    Some(SharedSourceDelivery {
        root_path: physical.parent()?.to_string_lossy().into_owned(),
        artifact_path: first.real_path.clone(),
        sources: group
            .into_iter()
            .map(|source| domain::installation::SharedSourceIdentity {
                source_id: source.id.clone(),
                logical_path: source.logical_path.clone(),
                real_path: source.real_path.clone(),
            })
            .collect(),
    })
}
