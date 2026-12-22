//! Native delivery and adoption payload preparation for the `SQLite` backend.

use domain::{
    discovery::DiscoveryCandidate,
    resource::{
        InstructionConfig, InstructionPlacement, NativeSourceRef, ResourceKind, SourceStatus,
    },
};
use storage::authoring::{AdoptedResourceFile, AdoptedResourceInput};

/// A discovery candidate that cannot be turned into an adoption payload.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AdoptionInputError {
    #[error("discovery candidate has no source location")]
    MissingLocation,
    #[error(transparent)]
    SourceIdentity(#[from] serde_json::Error),
}

pub(crate) fn adopted_input(
    candidate: &DiscoveryCandidate,
) -> Result<AdoptedResourceInput, AdoptionInputError> {
    let format = candidate
        .item
        .locations
        .first()
        .map(|location| location.format)
        .ok_or(AdoptionInputError::MissingLocation)?;
    let sources = candidate
        .item
        .locations
        .iter()
        .map(|location| {
            // Coalescing and newly available Harnesses can reorder locations or change the
            // candidate id. The persisted source identity must depend only on its location.
            let identity = serde_json::to_vec(&(
                location.harness,
                location.scope,
                &location.project_id,
                location.format,
                &location.logical_path,
                &location.real_path,
            ))?;
            Ok(NativeSourceRef {
                id: format!("native:{}", harnesses::fingerprint::sha256(identity)),
                harness: location.harness,
                scope: location.scope,
                project_id: location.project_id.clone(),
                logical_path: location.logical_path.clone(),
                real_path: location.real_path.clone(),
                format: location.format,
                adopted_digest: candidate.item.fingerprint.clone(),
                delivered_bundle_digest: None,
                status: SourceStatus::InSync,
                ownership: location.ownership,
                approved_digest: None,
                observed_digest: Some(candidate.item.fingerprint.clone()),
            })
        })
        .collect::<Result<Vec<_>, AdoptionInputError>>()?;
    let instruction = (candidate.item.kind == ResourceKind::Instruction).then(|| {
        let location = candidate.item.locations.first();
        InstructionConfig {
            harness: None,
            placement: match location.map(|location| location.scope) {
                Some(domain::resource::Scope::User) | None => InstructionPlacement::User,
                Some(domain::resource::Scope::Project) => InstructionPlacement::ProjectRoot,
            },
            relative_path: location.and_then(|location| location.relative_path.clone()),
        }
    });
    Ok(AdoptedResourceInput {
        name: candidate.item.name.clone(),
        description: candidate.item.description.clone(),
        kind: candidate.item.kind,
        invocation_policy: candidate.invocation_policy,
        instruction,
        format,
        entrypoint_path: candidate.item.entrypoint_path.clone(),
        files: candidate
            .files
            .iter()
            .map(|file| AdoptedResourceFile {
                relative_path: file.manifest.relative_path.clone(),
                content: file.content.clone(),
                executable: file.manifest.executable,
                media_type: file.manifest.media_type.clone(),
            })
            .collect(),
        sources,
        linked_resource_id: candidate.item.linked_resource_id.clone(),
        delivered_command_harness: None,
        declared: harnesses::discovery::candidate_metadata::declared_metadata(candidate),
    })
}

/// The harness whose Command `candidate` may be, delivered as a Skill: every location is where that harness takes Commands as Skills, or in the plugin folder an
/// earlier Kitling delivered them into. Its bytes decide ([`storage::authoring`]).
pub(crate) fn delivered_command_harness(
    environment: &harnesses::inventory::HarnessEnvironment,
    candidate: &DiscoveryCandidate,
) -> Option<domain::harness::HarnessId> {
    if candidate.item.kind != ResourceKind::Skill {
        return None;
    }
    let mut harnesses = candidate.item.locations.iter().map(|location| {
        (location.scope == domain::resource::Scope::User)
            .then(|| {
                [&location.logical_path, &location.real_path]
                    .into_iter()
                    .find_map(|path| {
                        harnesses::catalog::commands_as_skills_harness(
                            environment,
                            std::path::Path::new(path),
                        )
                    })
            })
            .flatten()
    });
    let first = harnesses.next()??;
    harnesses
        .all(|harness| harness == Some(first))
        .then_some(first)
}
