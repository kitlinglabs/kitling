//! Resource validation, lifecycle transitions, and source-tracking behaviour.

use crate::errors::ValidationError;
use crate::identifiers::{
    BundleDigest, CanonicalRelativePath, ResourceName, ResourceSlug, SourceId, TagSet,
};
use crate::resource::{
    InstructionConfig, InvocationPolicy, NativeSourceRef, RepresentationFormat, Resource,
    ResourceEffect, ResourceFields, ResourceFile, ResourceKind, ResourceTransition,
    SourceOwnership, SourceStatus,
};
use std::collections::HashSet;

impl Resource {
    /// Updates ambient instruction placement while preserving the Resource invariant.
    ///
    /// # Errors
    ///
    /// Returns a validation error when this is not an Instruction resource or the resulting
    /// aggregate is invalid.
    pub fn update_instruction(
        &mut self,
        instruction: InstructionConfig,
    ) -> Result<(), ValidationError> {
        if self.kind != ResourceKind::Instruction {
            return Err(ValidationError::new(
                "Only Instruction resources can define instruction placement",
                "instruction",
            ));
        }
        self.mutate_validated(|fields| fields.instruction = Some(instruction))
    }

    /// Builds a Resource from a complete wire-compatible field set after validating invariants.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the field set does not describe a complete, safe Resource.
    pub fn try_from_fields(fields: ResourceFields) -> Result<Self, ValidationError> {
        let resource = Self { fields };
        resource.validate()?;
        Ok(resource)
    }

    /// Returns the owned wire-compatible field set.
    #[must_use]
    pub fn into_fields(self) -> ResourceFields {
        self.fields
    }

    /// Updates display metadata and tags as one validated transition.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the resulting name, slug, tags, or aggregate is invalid.
    pub fn update_metadata(
        &mut self,
        name: String,
        slug: String,
        description: String,
        tags: Vec<String>,
    ) -> Result<(), ValidationError> {
        let name = ResourceName::try_new(name)?;
        let slug = ResourceSlug::try_new(slug)?;
        let tags = TagSet::try_new(tags)?;
        self.mutate_validated(|fields| {
            name.as_str().clone_into(&mut fields.name);
            fields.slug = slug;
            fields.description = description;
            fields.tags = tags.into_inner();
        })
    }

    /// Updates invocation behavior while keeping Instruction resources ambient-only.
    ///
    /// # Errors
    ///
    /// Returns a validation error when an Instruction is assigned invocation policy.
    pub fn update_invocation_policy(
        &mut self,
        policy: InvocationPolicy,
    ) -> Result<(), ValidationError> {
        if self.kind == ResourceKind::Instruction && policy != InvocationPolicy::default() {
            return Err(ValidationError::new(
                "Instruction resources cannot define invocation policy",
                "invocationPolicy",
            ));
        }
        self.fields.invocation_policy = policy;
        Ok(())
    }

    /// Replaces canonical bundle metadata and returns the validated Resource transition.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the entrypoint, manifest, digest, or resulting aggregate
    /// is invalid. The previous bundle remains intact on error.
    pub fn replace_bundle(
        &self,
        format: RepresentationFormat,
        entrypoint_path: String,
        entrypoint_content: String,
        bundle_digest: BundleDigest,
        files: Vec<ResourceFile>,
        updated_at: String,
    ) -> Result<ResourceTransition, ValidationError> {
        let mut next_resource = self.clone();
        next_resource.fields.format = format;
        next_resource.fields.entrypoint_path = entrypoint_path;
        next_resource.fields.entrypoint_content = entrypoint_content;
        next_resource.fields.bundle_digest = bundle_digest;
        next_resource.fields.files = files;
        next_resource.fields.updated_at = updated_at;
        next_resource.validate()?;
        self.transition_to(next_resource)
    }

    /// Builds one validated transition from a complete wire-compatible field replacement.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the replacement is invalid or changes Resource identity.
    pub fn transition_fields(
        &self,
        next_fields: ResourceFields,
    ) -> Result<ResourceTransition, ValidationError> {
        let next_resource = Self {
            fields: next_fields,
        };
        next_resource.validate()?;
        self.transition_to(next_resource)
    }

    /// Describes the effects between two already-validated Resources.
    ///
    /// The identity must remain stable. The returned transition is pure after validation and can
    /// be materialized by the Library storage Module together with related receipt effects.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the replacement changes Resource identity.
    pub fn transition_to(
        &self,
        next_resource: Self,
    ) -> Result<ResourceTransition, ValidationError> {
        if self.id != next_resource.id {
            return Err(ValidationError::new(
                "Resource transitions must preserve identity",
                "id",
            ));
        }
        Ok(ResourceTransition {
            effect: self.target_artifact_change(&next_resource),
            next_resource,
        })
    }

    /// Replaces native-source provenance after validating every source identity.
    ///
    /// # Errors
    ///
    /// Returns a validation error when any source identity or resulting aggregate is invalid.
    pub fn replace_sources(
        &mut self,
        sources: Vec<NativeSourceRef>,
    ) -> Result<(), ValidationError> {
        self.mutate_validated(|fields| fields.sources = sources)
    }

    /// Changes a set of source statuses and optional timestamp as one validated transition.
    ///
    /// # Errors
    ///
    /// Returns a validation error when any source does not exist or the resulting aggregate is
    /// invalid.
    pub fn transition_source_statuses<'a>(
        &self,
        changes: impl IntoIterator<Item = (&'a str, SourceStatus)>,
        updated_at: Option<String>,
    ) -> Result<ResourceTransition, ValidationError> {
        let mut next_resource = self.clone();
        for (source_id, status) in changes {
            let Some(source) = next_resource
                .fields
                .sources
                .iter_mut()
                .find(|source| source.id == source_id)
            else {
                return Err(ValidationError::new(
                    "Native source was not found",
                    "sourceId",
                ));
            };
            source.status = status;
        }
        if let Some(updated_at) = updated_at {
            next_resource.fields.updated_at = updated_at;
        }
        next_resource.validate()?;
        self.transition_to(next_resource)
    }

    /// Records who owns one source's files, as the latest observation found them: a commit or
    /// a `git rm --cached` changes it without the source moving. Ownership is not a Target
    /// artifact input, so this produces no effect.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the source does not exist.
    pub fn set_source_ownership(
        &mut self,
        source_id: &str,
        ownership: SourceOwnership,
    ) -> Result<(), ValidationError> {
        let Some(source) = self
            .fields
            .sources
            .iter_mut()
            .find(|source| source.id == source_id)
        else {
            return Err(ValidationError::new(
                "Native source was not found",
                "sourceId",
            ));
        };
        source.ownership = ownership;
        Ok(())
    }

    /// Records the bundle digest the latest observation read at one source's location
    /// ([`super::NativeSourceRef::observed_digest`]). Not a Target artifact input, so this
    /// produces no effect.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the source does not exist.
    pub fn set_source_observed_digest(
        &mut self,
        source_id: &str,
        digest: &str,
    ) -> Result<(), ValidationError> {
        let Some(source) = self
            .fields
            .sources
            .iter_mut()
            .find(|source| source.id == source_id)
        else {
            return Err(ValidationError::new(
                "Native source was not found",
                "sourceId",
            ));
        };
        source.observed_digest = Some(digest.to_owned());
        Ok(())
    }

    /// Lets the version the person just saved or restored in Kitling be written over every
    /// committed source of this Resource: it becomes a change in git for them to commit. Any
    /// later version from elsewhere (an agent, an update, sync) is not approved, so Kitling
    /// leaves the committed files alone again. Produces no effect of its own.
    pub fn approve_committed_sources(&mut self) {
        let digest = self.fields.bundle_digest.to_string();
        for source in &mut self.fields.sources {
            if !source.ownership.is_uncommitted() {
                source.approved_digest = Some(digest.clone());
            }
        }
    }

    /// Removes one source provenance entry.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the source does not exist or the resulting aggregate is
    /// invalid.
    pub fn remove_source(&mut self, source_id: &str) -> Result<(), ValidationError> {
        let mut sources = self.fields.sources.clone();
        let Some(index) = sources.iter().position(|source| source.id == source_id) else {
            return Err(ValidationError::new(
                "Native source was not found",
                "sourceId",
            ));
        };
        sources.remove(index);
        self.replace_sources(sources)
    }

    /// Replaces one source provenance entry by index.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the index or resulting source set is invalid.
    pub fn replace_source_at(
        &mut self,
        index: usize,
        source: NativeSourceRef,
    ) -> Result<(), ValidationError> {
        let mut sources = self.fields.sources.clone();
        let Some(slot) = sources.get_mut(index) else {
            return Err(ValidationError::new(
                "Native source was not found",
                "sourceId",
            ));
        };
        *slot = source;
        self.replace_sources(sources)
    }

    /// Removes all native-source provenance when producing a portable snapshot.
    pub fn clear_sources(&mut self) {
        self.fields.sources.clear();
    }

    /// Hydrates the verified entrypoint text without changing bundle identity.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the hydrated aggregate is invalid.
    pub fn hydrate_entrypoint_content(&mut self, content: String) -> Result<(), ValidationError> {
        self.mutate_validated(|fields| fields.entrypoint_content = content)
    }

    /// Clears hydrated entrypoint text for a bounded metadata-only projection.
    pub fn clear_entrypoint_content(&mut self) {
        self.fields.entrypoint_content.clear();
    }

    /// Updates the last-modified timestamp after an already-validated transition.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the timestamp is empty or the aggregate becomes invalid.
    pub fn touch(&mut self, updated_at: String) -> Result<(), ValidationError> {
        self.mutate_validated(|fields| fields.updated_at = updated_at)
    }

    /// Adds one native source if it is not already present.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the source identity or resulting aggregate is invalid.
    pub fn add_source(&mut self, source: NativeSourceRef) -> Result<(), ValidationError> {
        let mut sources = self.fields.sources.clone();
        sources.push(source);
        self.replace_sources(sources)
    }

    /// Applies one in-place field mutation, restoring the previous fields when the result is
    /// invalid.
    fn mutate_validated(
        &mut self,
        mutate: impl FnOnce(&mut ResourceFields),
    ) -> Result<(), ValidationError> {
        let previous = self.fields.clone();
        mutate(&mut self.fields);
        if let Err(error) = self.validate() {
            self.fields = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Validates the invariant-bearing portion of a Resource at an adapter boundary.
    ///
    /// # Errors
    ///
    /// Returns a validation error when identity, naming, tags, paths, source identities, or the
    /// entrypoint/bundle relationship is invalid.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.kind == ResourceKind::Instruction
            && self.invocation_policy != InvocationPolicy::default()
        {
            return Err(ValidationError::new(
                "Instruction resources cannot define invocation policy",
                "invocationPolicy",
            ));
        }
        if self.kind != ResourceKind::Instruction && self.instruction.is_some() {
            return Err(ValidationError::new(
                "Only Instruction resources can define instruction placement",
                "instruction",
            ));
        }
        ResourceName::try_new(self.name.clone())?;
        TagSet::try_new(self.tags.clone())?;
        CanonicalRelativePath::try_new(self.entrypoint_path.clone())?;
        let mut paths = HashSet::with_capacity(self.files.len());
        for file in &self.files {
            CanonicalRelativePath::try_new(file.relative_path.clone())?;
            if !paths.insert(file.relative_path.as_str()) {
                return Err(ValidationError::new(
                    "Resource bundle contains duplicate paths",
                    "files",
                ));
            }
        }
        if !paths.contains(self.entrypoint_path.as_str()) {
            return Err(ValidationError::new(
                "Resource entrypoint is absent from its bundle",
                "entrypointPath",
            ));
        }
        let mut source_ids = HashSet::with_capacity(self.sources.len());
        for source in &self.sources {
            SourceId::try_new(source.id.clone())?;
            if !source_ids.insert(source.id.as_str()) {
                return Err(ValidationError::new(
                    "Resource contains duplicate native source ids",
                    "sources",
                ));
            }
        }
        Ok(())
    }

    /// Describes a canonical digest transition without mutating the Resource.
    #[must_use]
    pub fn target_artifact_change(&self, next: &Self) -> Option<ResourceEffect> {
        self.target_artifact_inputs_differ(next)
            .then(|| ResourceEffect::TargetArtifactChanged {
                resource_id: self.id.clone(),
                previous_digest: self.bundle_digest.clone(),
                next_digest: next.bundle_digest.clone(),
            })
    }

    fn target_artifact_inputs_differ(&self, next: &Self) -> bool {
        self.name != next.name
            || self.slug != next.slug
            || self.description != next.description
            || self.kind != next.kind
            || self.invocation_policy != next.invocation_policy
            || self.instruction != next.instruction
            || self.format != next.format
            || self.entrypoint_path != next.entrypoint_path
            || self.entrypoint_content != next.entrypoint_content
            || self.bundle_digest != next.bundle_digest
            || self.files != next.files
    }
}
