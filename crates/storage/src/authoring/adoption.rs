//! Adopting native harness resources.

use super::bundle_transaction::{
    AuthorityChange, CanonicalBundleWrite, UpstreamCommit, commit, commit_authority,
    commit_metadata, manifest_for,
};
use super::resources::apply_resource_transition;
use super::validation::{
    ensure_unique_slug, validate_description, validate_generated, validate_name,
    validate_relative_path, validate_resource_id,
};
use super::write_session::{hydrate_for_write, load_for_write};
use super::{
    AdoptedResourceInput, AuthoringError, BundleContent, Clock, CopyOrigin, IdGenerator,
    LibraryWriteSession, PreparedNativeAdoption, ResourceAuthoring,
};
use crate::library_store::RevisionOrigins;
use domain::{
    errors::{ConflictError, NotFoundError, ValidationError},
    identifiers::BundleDigest,
    library::LibrarySnapshot,
    reconciliation::{bundle_manifests_match, receipt_holds_manifest},
    resource::{
        NativeSourceRef, Resource, ResourceFields, ResourceKind, ResourceOrigin, SourceStatus,
        slugify,
    },
};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    #[cfg(any(test, feature = "test-support"))]
    pub fn adopt_native_resource(
        &self,
        data_root: &Path,
        input: AdoptedResourceInput,
    ) -> Result<Resource, AuthoringError> {
        let mut outcomes = self.adopt_native_resources(data_root, vec![input])?;
        outcomes.pop().ok_or_else(|| {
            AuthoringError::RecoveryRequired("single-resource adoption returned no outcome".into())
        })?
    }

    /// Adopts a native-resource batch under one Library lock and one authoritative publication.
    ///
    /// Later candidates observe what earlier ones in the batch added. A possible delivered copy
    /// of a Command is planned after the rest, once the Command it may join is there. Validation
    /// and conflict failures are returned in their input positions without stopping the others;
    /// lock, recovery, filesystem, and publication failures abort the whole batch.
    pub fn adopt_native_resources(
        &self,
        data_root: &Path,
        inputs: Vec<AdoptedResourceInput>,
    ) -> Result<Vec<Result<Resource, AuthoringError>>, AuthoringError> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let initial_snapshot = load_for_write(&mut session, true)?;
        let store = session.store()?;
        let guards = AdoptionGuards {
            trusted: store.trusted_project_ids()?,
            upstream_members: store.upstream_member_ids()?,
        };

        let mut snapshot = initial_snapshot;
        let mut prepared = Vec::with_capacity(inputs.len());
        let mut planned_outcomes = Vec::with_capacity(inputs.len());
        let mut canonical_change_positions = HashMap::new();
        let mut canonical_changes = Vec::new();
        let mut snapshot_changed = false;

        let (delivered_copies, mut rest): (Vec<_>, Vec<_>) = inputs
            .into_iter()
            .enumerate()
            .partition(|(_, input)| input.delivered_command_harness.is_some());
        fullest_copies_first(&mut rest);
        for (position, input) in rest.into_iter().chain(delivered_copies) {
            match self.prepare_native_adoption(
                (data_root, prepared.as_slice()),
                &mut snapshot,
                input,
                &guards,
            ) {
                Ok(adoption) => {
                    let prepared_index = prepared.len();
                    if adoption.writes_canonical {
                        let resource_id = adoption.resource.id.clone();
                        if let Some(position) = canonical_change_positions.get(&resource_id) {
                            canonical_changes[*position] = prepared_index;
                        } else {
                            canonical_change_positions.insert(resource_id, canonical_changes.len());
                            canonical_changes.push(prepared_index);
                        }
                    }
                    snapshot_changed |= adoption.changes_snapshot;
                    prepared.push(adoption);
                    planned_outcomes.push((position, Ok(prepared_index)));
                }
                Err(error) => planned_outcomes.push((position, Err(error))),
            }
        }

        hydrate_existing_adoptions(data_root, &mut prepared)?;

        // Only an adoption that writes the copy's bytes as the canonical bundle is a change
        // adopted from that source. Linking a copy to an existing Resource keeps the Library's
        // bytes and only changes machine-local sources, so it appends no revision at all.
        let mut origins = RevisionOrigins::default();
        for adoption in prepared.iter().filter(|adoption| adoption.writes_canonical) {
            if let Some(source) = adoption.sources.first() {
                origins.insert_adopted(adoption.resource.id.to_string(), source);
            }
        }
        if canonical_changes.is_empty() {
            if snapshot_changed {
                commit_metadata(&mut session, &snapshot, &origins)?;
            }
        } else {
            let writes = canonical_changes
                .into_iter()
                .map(|index| CanonicalBundleWrite {
                    resource_id: &prepared[index].resource.id,
                    bundle: &prepared[index].bundle,
                })
                .collect::<Vec<_>>();
            commit_authority(
                &mut session,
                &snapshot,
                &self.ids,
                AuthorityChange::Write {
                    writes: &writes,
                    origins: &origins,
                    upstream: UpstreamCommit::default(),
                    meta: Vec::new(),
                },
            )?;
        }

        planned_outcomes.sort_by_key(|(position, _)| *position);
        Ok(planned_outcomes
            .into_iter()
            .map(|(_, outcome)| outcome.map(|index| prepared[index].resource.clone()))
            .collect())
    }

    /// Records the files of `source`'s copy as the newest revision of `resource_id`, so replacing
    /// the Resource loses nothing of it. Refused when the Resource changed since
    /// `expected_bundle_digest` was read.
    pub fn record_copy_revision(
        &self,
        data_root: &Path,
        resource_id: &str,
        expected_bundle_digest: &str,
        (source, origin): (&NativeSourceRef, CopyOrigin),
        files: Vec<super::AdoptedResourceFile>,
    ) -> Result<Resource, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, false)?;
        let index = snapshot
            .resources
            .iter()
            .position(|resource| resource.id == resource_id)
            .ok_or_else(|| {
                NotFoundError::new("Resource was not found", "Resource", resource_id.to_owned())
            })?;
        if snapshot.resources[index].bundle_digest != expected_bundle_digest {
            return Err(ConflictError::new(
                "The Resource changed before its harness copy was recorded",
                resource_id.to_owned(),
            )
            .into());
        }
        hydrate_for_write(data_root, &mut snapshot.resources[index])?;
        let current = &snapshot.resources[index];
        let (bundle, manifest, entrypoint_content) =
            adopted_bundle(files, &current.entrypoint_path)?;
        let transition = current.replace_bundle(
            current.format,
            current.entrypoint_path.clone(),
            entrypoint_content,
            BundleDigest::of_manifest(&manifest),
            manifest,
            validate_generated(&self.clock.now(), "clock")?,
        )?;
        apply_resource_transition(&mut snapshot, index, transition)?;
        let mut origins = RevisionOrigins::default();
        match origin {
            CopyOrigin::Adopted => origins.insert_adopted(resource_id, source),
            CopyOrigin::EditedInHarness => origins.insert_edited_in_harness(resource_id, source),
        }
        commit(
            &mut session,
            &snapshot,
            resource_id,
            &bundle,
            &origins,
            &self.ids,
        )?;
        Ok(snapshot.resources[index].clone())
    }

    #[allow(clippy::too_many_lines)]
    fn prepare_native_adoption(
        &self,
        (data_root, batch): (&Path, &[PreparedNativeAdoption]),
        snapshot: &mut LibrarySnapshot,
        input: AdoptedResourceInput,
        guards: &AdoptionGuards,
    ) -> Result<PreparedNativeAdoption, AuthoringError> {
        let AdoptedResourceInput {
            name: input_name,
            description: input_description,
            kind,
            invocation_policy,
            instruction,
            format,
            entrypoint_path,
            files,
            sources,
            linked_resource_id,
            delivered_command_harness,
            declared: _,
        } = input;
        let name = validate_name(&input_name)?;
        let slug = slugify(&name);
        let description = validate_description(&input_description)?;
        let (bundle, manifest, entrypoint_content) = adopted_bundle(files, &entrypoint_path)?;
        let bundle_digest = BundleDigest::of_manifest(&manifest);
        // A Command Kitling delivered as a skill into its own plugin folder is that Command's
        // copy: the one the Command already tracks there, whatever its bytes, or one holding the
        // same-named Command as delivery writes it. Any other Skill there stays a Skill.
        let delivered_command = delivered_command_harness
            .filter(|_| kind == ResourceKind::Skill)
            .and_then(|harness| {
                let linked = linked_resource_id
                    .as_ref()
                    .and_then(|id| snapshot.resources.iter().position(|r| &r.id == id));
                match linked {
                    Some(index) if snapshot.resources[index].kind != ResourceKind::Command => None,
                    Some(index) if same_source_identity(&snapshot.resources[index], &sources) => {
                        Some(index)
                    }
                    _ => snapshot.resources.iter().position(|resource| {
                        resource.kind == ResourceKind::Command
                            && engine::plugin_name::answers_to(resource, &slug)
                            && may_share_resource(resource, &sources, guards)
                            && self.holds_delivered_command(
                                (data_root, batch),
                                resource,
                                (harness, domain::resource::Scope::User),
                                &bundle,
                            )
                    }),
                }
            });
        let (kind, linked_resource_id) = match delivered_command {
            Some(index) => (
                ResourceKind::Command,
                Some(snapshot.resources[index].id.to_string()),
            ),
            None => (kind, linked_resource_id),
        };
        let sources = sources
            .into_iter()
            .map(|mut source| {
                // Keep the persisted identity when discovery observes the same native location
                // again.
                let existing = snapshot
                    .resources
                    .iter()
                    .filter(|resource| resource.kind == kind)
                    .flat_map(|resource| &resource.sources)
                    .find(|existing| same_native_source_location(existing, &source));
                if let Some(existing) = existing {
                    source.clone_from(existing);
                }
                validate_generated(&source.id, "sourceId")?;
                source.adopted_digest = bundle_digest.to_string();
                source.delivered_bundle_digest = None;
                source.status = SourceStatus::InSync;
                // The copy's own bytes as read now, whatever baseline it joins with below.
                source.observed_digest = Some(bundle_digest.to_string());
                Ok(source)
            })
            .collect::<Result<Vec<_>, AuthoringError>>()?;

        let linked_index = linked_resource_id
            .as_ref()
            .map(|id| {
                snapshot
                    .resources
                    .iter()
                    .position(|resource| &resource.id == id)
                    .ok_or_else(|| {
                        NotFoundError::new("Resource was not found", "Resource", id.clone())
                    })
            })
            .transpose()?
            .filter(|index| {
                same_source_identity(&snapshot.resources[*index], &sources)
                    || may_share_resource(&snapshot.resources[*index], &sources, guards)
            });
        if let Some(index) = linked_index {
            let current = &snapshot.resources[index];
            if current.kind != kind
                || (current.slug != slug
                    && !bundle_manifests_match(&current.files, &manifest)
                    && !sources.iter().any(|source| {
                        current
                            .sources
                            .iter()
                            .any(|existing| same_source(existing, source))
                    }))
            {
                return Err(ConflictError::new(
                    "The discovered resource no longer matches its reconciliation target",
                    input_name,
                )
                .into());
            }
        }
        let existing_index = linked_index.or_else(|| {
            snapshot
                .resources
                .iter()
                .position(|resource| {
                    resource.kind == kind
                        && sources.iter().any(|source| {
                            resource
                                .sources
                                .iter()
                                .any(|existing| same_source(existing, source))
                        })
                })
                .or_else(|| {
                    snapshot.resources.iter().position(|resource| {
                        resource.kind == kind
                            && engine::plugin_name::answers_to(resource, &slug)
                            && may_share_trust(resource, &sources, guards)
                            && (!guards.upstream_members.contains(resource.id.as_str())
                                || !self.holds_kitlings_bytes(
                                    (data_root, batch),
                                    snapshot,
                                    resource,
                                    (&entrypoint_path, &bundle, &manifest),
                                    &sources,
                                ))
                    })
                })
                .or_else(|| {
                    snapshot.resources.iter().position(|resource| {
                        resource.kind == kind
                            && bundle_manifests_match(&resource.files, &manifest)
                            && may_share_resource(resource, &sources, guards)
                    })
                })
        });
        if let Some(index) = existing_index {
            let mut resource = snapshot.resources[index].clone();
            // A copy with other bytes than the Library version is the user's own. One that joins
            // by name takes the Library version it was compared with as its baseline (its own
            // digest stays the one it was observed with, so a later edit to it is never adopted
            // as the Library's next version), and a location the Resource already tracks keeps
            // its baseline, so every overwrite and deletion guard keyed on the baseline treats
            // the difference as their edit. A new copy that differs only by the fields Kitling
            // writes for each Harness (its invocation keys) is Kitling's instead: its own digest
            // stays its baseline, so delivery updates it for as long as it stays as adopted. So
            // is a new copy of a Command that holds what delivery writes for its Harness, whose
            // format may carry less than the Library version (a Codex prompt is the body alone).
            let differs = !bundle_manifests_match(&resource.files, &manifest)
                && !delivered_by_kitling(snapshot, &resource, &manifest);
            let library_digest = BundleDigest::of_manifest(&resource.files).to_string();
            let is_known = |source: &NativeSourceRef| {
                resource.sources.iter().any(|existing| {
                    existing.id == source.id || same_native_source_location(existing, source)
                })
            };
            let kitlings = differs
                && !sources.iter().all(is_known)
                && (delivered_command.is_some()
                    || self.holds_library_files(
                        (data_root, batch),
                        &resource,
                        &entrypoint_path,
                        &bundle,
                    )
                    || (kind == ResourceKind::Command
                        && sources.iter().any(|source| {
                            self.holds_delivered_command(
                                (data_root, batch),
                                &resource,
                                (source.harness, source.scope),
                                &bundle,
                            )
                        }))
                    || (kind == ResourceKind::Agent
                        && sources.iter().any(|source| {
                            self.holds_delivered_agent(
                                (data_root, batch),
                                &resource,
                                (source.harness, source.scope),
                                &bundle,
                            )
                        })));
            let sources = sources
                .into_iter()
                .map(|mut source| {
                    let known = resource.sources.iter().find(|existing| {
                        existing.id == source.id || same_native_source_location(existing, &source)
                    });
                    match known {
                        Some(existing) if differs => existing.clone(),
                        None if differs && !kitlings => {
                            source.adopted_digest.clone_from(&library_digest);
                            source
                        }
                        _ => source,
                    }
                })
                .collect::<Vec<_>>();
            let mut merged_sources = resource.sources.clone();
            for source in &sources {
                if let Some(existing) = merged_sources.iter_mut().find(|existing| {
                    existing.id == source.id || same_native_source_location(existing, source)
                }) {
                    existing.clone_from(source);
                } else {
                    merged_sources.push(source.clone());
                }
            }
            let changed = merged_sources != resource.sources;
            if changed {
                merged_sources.sort_by(|left, right| left.id.cmp(&right.id));
                resource.replace_sources(merged_sources)?;
                resource.touch(validate_generated(&self.clock.now(), "clock")?)?;
                let transition = snapshot.resources[index].transition_to(resource.clone())?;
                apply_resource_transition(snapshot, index, transition)?;
            }
            return Ok(PreparedNativeAdoption {
                resource,
                bundle,
                sources,
                writes_canonical: false,
                changes_snapshot: changed,
            });
        }

        // Kitling's own bytes never become a Resource: a copy that holds exactly some Resource's
        // Library files or one of its delivered copies (seen through another Harness's folder, or
        // left without a receipt by a crash), or its same-slug Resource's Library files apart from
        // the invocation fields Kitling writes, is that Resource, kept unchanged and given no
        // source, so one that follows an upstream source keeps its one baseline. An untrusted
        // Project's copy stays apart from the user's Resources as above.
        let candidate_untrusted = sources
            .iter()
            .any(|source| untrusted_project_source(source, &guards.trusted));
        if !candidate_untrusted
            && let Some(index) = snapshot.resources.iter().position(|resource| {
                (resource.kind == kind
                    && (bundle_manifests_match(&resource.files, &manifest)
                        || delivered_by_kitling(snapshot, resource, &manifest)
                        || (engine::plugin_name::answers_to(resource, &slug)
                            && (self.holds_library_files(
                                (data_root, batch),
                                resource,
                                &entrypoint_path,
                                &bundle,
                            ) || (kind == ResourceKind::Agent
                                && !sources.is_empty()
                                && sources.iter().all(|source| {
                                    self.holds_delivered_agent(
                                        (data_root, batch),
                                        resource,
                                        (source.harness, source.scope),
                                        &bundle,
                                    )
                                }))))))
                    || (kind == ResourceKind::Skill
                        && delivered_command_harness.is_some_and(|harness| {
                            resource.kind == ResourceKind::Command
                                && engine::plugin_name::answers_to(resource, &slug)
                                && self.holds_delivered_command(
                                    (data_root, batch),
                                    resource,
                                    (harness, domain::resource::Scope::User),
                                    &bundle,
                                )
                        }))
            })
        {
            return Ok(PreparedNativeAdoption {
                resource: snapshot.resources[index].clone(),
                bundle,
                sources: Vec::new(),
                writes_canonical: false,
                changes_snapshot: false,
            });
        }

        // A same-name Resource this one may not join keeps its slug; this one takes a free one.
        let slug = free_slug(snapshot, slug, kind)?;
        ensure_unique_slug(snapshot, &slug, kind, None)?;
        let resource_id = validate_resource_id(&self.ids.next_id())?;
        let timestamp = validate_generated(&self.clock.now(), "clock")?;
        let resource = Resource::try_from_fields(ResourceFields {
            id: resource_id,
            name,
            slug,
            description: adopted_description(description, &input_name, kind),
            kind,
            invocation_policy,
            instruction: (kind == ResourceKind::Instruction)
                .then(|| instruction.clone().unwrap_or_default()),
            version: "1.0.0".to_owned(),
            author: "Native harness".to_owned(),
            tags: Vec::new(),
            created_at: timestamp.clone(),
            updated_at: timestamp,
            origin: ResourceOrigin::AdoptedFromHarness,
            format,
            entrypoint_path,
            entrypoint_content,
            bundle_digest,
            files: manifest,
            sources: sources.clone(),
        })?;
        snapshot.resources.insert(0, resource.clone());
        Ok(PreparedNativeAdoption {
            resource,
            bundle,
            sources,
            writes_canonical: true,
            changes_snapshot: true,
        })
    }

    /// Whether a found copy holds `resource`'s Library files or one of Kitling's delivered
    /// copies of it, rather than the person's own content.
    fn holds_kitlings_bytes(
        &self,
        prepared: (&Path, &[PreparedNativeAdoption]),
        snapshot: &LibrarySnapshot,
        resource: &Resource,
        (entrypoint_path, bundle, manifest): (
            &str,
            &[BundleContent],
            &[domain::resource::ResourceFile],
        ),
        sources: &[NativeSourceRef],
    ) -> bool {
        let delivered_to = |source: &NativeSourceRef| (source.harness, source.scope);
        bundle_manifests_match(&resource.files, manifest)
            || delivered_by_kitling(snapshot, resource, manifest)
            || self.holds_library_files(prepared, resource, entrypoint_path, bundle)
            || (resource.kind == ResourceKind::Command
                && sources.iter().any(|source| {
                    self.holds_delivered_command(prepared, resource, delivered_to(source), bundle)
                }))
            || (resource.kind == ResourceKind::Agent
                && sources.iter().any(|source| {
                    self.holds_delivered_agent(prepared, resource, delivered_to(source), bundle)
                }))
    }

    /// Apart from the fields Kitling writes for each Harness. Files that cannot be read are not
    /// compared, and the copy stays the user's own.
    fn holds_library_files(
        &self,
        (data_root, batch): (&Path, &[PreparedNativeAdoption]),
        resource: &Resource,
        entrypoint_path: &str,
        bundle: &[BundleContent],
    ) -> bool {
        let Some(equivalence) = self.copy_equivalence else {
            return false;
        };
        if resource.entrypoint_path != entrypoint_path {
            return false;
        }
        let copy = pairs(bundle);
        if let Some(written) = batch
            .iter()
            .rev()
            .find(|adoption| adoption.writes_canonical && adoption.resource.id == resource.id)
        {
            return equivalence(entrypoint_path, &pairs(&written.bundle), &copy);
        }
        let Ok(library) = crate::load_resource_files(data_root, resource) else {
            return false;
        };
        let library = library
            .files()
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_slice()))
            .collect::<Vec<_>>();
        equivalence(entrypoint_path, &library, &copy)
    }

    /// A Command whose files cannot be read is not compared, and the copy stays apart from it.
    fn holds_delivered_command(
        &self,
        (data_root, batch): (&Path, &[PreparedNativeAdoption]),
        command: &Resource,
        (harness, scope): (domain::harness::HarnessId, domain::resource::Scope),
        bundle: &[BundleContent],
    ) -> bool {
        let Some(equivalence) = self.command_copy_equivalence else {
            return false;
        };
        let copy = pairs(bundle);
        if let Some(written) = batch
            .iter()
            .rev()
            .find(|adoption| adoption.writes_canonical && adoption.resource.id == command.id)
        {
            return equivalence(&written.resource, harness, scope, &copy);
        }
        let mut command = command.clone();
        hydrate_for_write(data_root, &mut command).is_ok()
            && equivalence(&command, harness, scope, &copy)
    }

    /// An Agent whose files cannot be read is not compared, and the copy stays apart from it.
    fn holds_delivered_agent(
        &self,
        (data_root, batch): (&Path, &[PreparedNativeAdoption]),
        agent: &Resource,
        (harness, scope): (domain::harness::HarnessId, domain::resource::Scope),
        bundle: &[BundleContent],
    ) -> bool {
        let Some(equivalence) = self.agent_copy_equivalence else {
            return false;
        };
        let copy = pairs(bundle);
        if let Some(written) = batch
            .iter()
            .rev()
            .find(|adoption| adoption.writes_canonical && adoption.resource.id == agent.id)
        {
            return equivalence(&written.resource, harness, scope, &copy);
        }
        let mut agent = agent.clone();
        hydrate_for_write(data_root, &mut agent).is_ok()
            && equivalence(&agent, harness, scope, &copy)
    }
}

fn pairs(files: &[BundleContent]) -> Vec<(&str, &[u8])> {
    files
        .iter()
        .map(|file| (file.relative_path.as_str(), file.content.as_slice()))
        .collect()
}

/// The fullest copy states most about the Resource ([`AdoptedResourceInput::declared`]) and
/// becomes its version. Equally full copies keep the batch order.
fn fullest_copies_first(inputs: &mut Vec<(usize, AdoptedResourceInput)>) {
    let mut groups = HashMap::new();
    let mut keyed = std::mem::take(inputs)
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            let group = *groups
                .entry((entry.1.kind, slugify(&entry.1.name)))
                .or_insert(index);
            (group, entry)
        })
        .collect::<Vec<_>>();
    keyed.sort_by_key(|(group, (_, input))| (*group, std::cmp::Reverse(input.declared.fullness())));
    inputs.extend(keyed.into_iter().map(|(_, entry)| entry));
}

pub(super) fn adopted_description(derived: String, name: &str, kind: ResourceKind) -> String {
    if derived.is_empty() {
        format!("{} {}", name.trim(), kind.wire_value())
    } else {
        derived
    }
}

pub(super) fn adopted_bundle(
    files: Vec<super::AdoptedResourceFile>,
    entrypoint_path: &str,
) -> Result<
    (
        Vec<BundleContent>,
        Vec<domain::resource::ResourceFile>,
        String,
    ),
    AuthoringError,
> {
    validate_relative_path(entrypoint_path)?;
    let bundle = files
        .into_iter()
        .map(|file| BundleContent {
            relative_path: file.relative_path,
            content: file.content,
            executable: file.executable,
            media_type: file.media_type,
        })
        .collect::<Vec<_>>();
    let manifest = manifest_for(&bundle)?;
    let entrypoint = bundle
        .iter()
        .find(|file| file.relative_path == entrypoint_path)
        .ok_or_else(|| {
            ValidationError::new(
                "Entrypoint must be included in the bundle",
                "entrypointPath",
            )
        })?;
    let entrypoint_content = String::from_utf8(entrypoint.content.clone())
        .map_err(|_| ValidationError::new("Entrypoint must be UTF-8 text", "entrypointPath"))?;
    Ok((bundle, manifest, entrypoint_content))
}

/// What adoption may not merge into: Resources withheld by untrusted Projects, and Resources
/// that follow an upstream source (one baseline is in charge, so a native copy never joins one).
pub(super) struct AdoptionGuards {
    trusted: BTreeSet<String>,
    upstream_members: BTreeSet<String>,
}

fn untrusted_project_source(source: &NativeSourceRef, trusted: &BTreeSet<String>) -> bool {
    source.scope == domain::resource::Scope::Project
        && !source
            .project_id
            .as_ref()
            .is_some_and(|project_id| trusted.contains(project_id))
}

fn same_source_identity(resource: &Resource, sources: &[NativeSourceRef]) -> bool {
    sources.iter().any(|source| {
        resource
            .sources
            .iter()
            .any(|existing| same_source(existing, source))
    })
}

fn same_source(left: &NativeSourceRef, right: &NativeSourceRef) -> bool {
    left.id == right.id
        && left.harness == right.harness
        && left.scope == right.scope
        && left.project_id == right.project_id
        && left.logical_path == right.logical_path
        && left.real_path == right.real_path
        && left.format == right.format
}

/// An untrusted Project's files never share a Resource with files from anywhere else, so the
/// user's own Resource keeps delivering and the Project's copy stays withheld. A Resource that
/// follows an upstream source takes no native copy here: only a same-name copy of the person's
/// own joins it (the join by name), so none ever becomes its upstream baseline.
fn may_share_resource(
    resource: &Resource,
    sources: &[NativeSourceRef],
    guards: &AdoptionGuards,
) -> bool {
    !guards.upstream_members.contains(resource.id.as_str())
        && may_share_trust(resource, sources, guards)
}

/// [`may_share_resource`]'s Project trust rule alone.
fn may_share_trust(
    resource: &Resource,
    sources: &[NativeSourceRef],
    guards: &AdoptionGuards,
) -> bool {
    let trusted = &guards.trusted;
    let candidate_untrusted = sources
        .iter()
        .any(|source| untrusted_project_source(source, trusted));
    if candidate_untrusted {
        !resource.sources.is_empty()
            && resource
                .sources
                .iter()
                .all(|source| untrusted_project_source(source, trusted))
    } else {
        !resource
            .sources
            .iter()
            .any(|source| untrusted_project_source(source, trusted))
    }
}

pub(super) fn free_slug(
    snapshot: &LibrarySnapshot,
    slug: domain::identifiers::ResourceSlug,
    kind: ResourceKind,
) -> Result<domain::identifiers::ResourceSlug, AuthoringError> {
    let taken = |candidate: &domain::identifiers::ResourceSlug| {
        snapshot
            .resources
            .iter()
            .any(|resource| resource.kind == kind && &resource.slug == candidate)
    };
    if !taken(&slug) {
        return Ok(slug);
    }
    for suffix in 2..=100 {
        let candidate = domain::identifiers::ResourceSlug::try_new(format!("{slug}-{suffix}"))
            .map_err(AuthoringError::from)?;
        if !taken(&candidate) {
            return Ok(candidate);
        }
    }
    Ok(slug)
}

fn delivered_by_kitling(
    snapshot: &LibrarySnapshot,
    resource: &Resource,
    manifest: &[domain::resource::ResourceFile],
) -> bool {
    snapshot
        .installation_receipts
        .iter()
        .filter(|receipt| receipt.resource_id == resource.id)
        .any(|receipt| receipt_holds_manifest(receipt, manifest))
}

fn same_native_source_location(left: &NativeSourceRef, right: &NativeSourceRef) -> bool {
    left.harness == right.harness
        && left.scope == right.scope
        && left.project_id == right.project_id
        && left.format == right.format
        && (left.logical_path == right.logical_path || left.real_path == right.real_path)
}

fn hydrate_existing_adoptions(
    data_root: &Path,
    prepared: &mut [PreparedNativeAdoption],
) -> Result<(), AuthoringError> {
    for adoption in prepared.iter_mut().filter(|adoption| {
        !adoption.writes_canonical && adoption.resource.entrypoint_content.is_empty()
    }) {
        hydrate_for_write(data_root, &mut adoption.resource)?;
    }
    Ok(())
}
