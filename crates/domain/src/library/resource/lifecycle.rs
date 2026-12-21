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

    pub fn try_from_fields(fields: ResourceFields) -> Result<Self, ValidationError> {
        let resource = Self {
            fields,
            plugin: None,
        };
        resource.validate()?;
        Ok(resource)
    }

    #[must_use]
    pub fn into_fields(self) -> ResourceFields {
        self.fields
    }

    /// The marketplace plugin this Resource follows as a member, if any (see the field).
    #[must_use]
    pub fn plugin(&self) -> Option<&str> {
        self.plugin.as_deref()
    }

    /// Records the marketplace plugin this Resource follows as a member: what the Library store
    /// read from its upstream membership.
    #[must_use]
    pub fn with_plugin(mut self, plugin: Option<String>) -> Self {
        self.plugin = plugin;
        self
    }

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

    pub fn transition_fields(
        &self,
        next_fields: ResourceFields,
    ) -> Result<ResourceTransition, ValidationError> {
        let next_resource = Self {
            fields: next_fields,
            plugin: self.plugin.clone(),
        };
        next_resource.validate()?;
        self.transition_to(next_resource)
    }

    /// Describes the effects between two already-validated Resources.
    ///
    /// The identity must remain stable. The returned transition is pure after validation and can
    /// be materialized by the Library storage Module together with related receipt effects.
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

    pub fn replace_sources(
        &mut self,
        sources: Vec<NativeSourceRef>,
    ) -> Result<(), ValidationError> {
        self.mutate_validated(|fields| fields.sources = sources)
    }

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

    pub fn clear_sources(&mut self) {
        self.fields.sources.clear();
    }

    pub fn hydrate_entrypoint_content(&mut self, content: String) -> Result<(), ValidationError> {
        self.mutate_validated(|fields| fields.entrypoint_content = content)
    }

    pub fn clear_entrypoint_content(&mut self) {
        self.fields.entrypoint_content.clear();
    }

    pub fn touch(&mut self, updated_at: String) -> Result<(), ValidationError> {
        self.mutate_validated(|fields| fields.updated_at = updated_at)
    }

    pub fn add_source(&mut self, source: NativeSourceRef) -> Result<(), ValidationError> {
        let mut sources = self.fields.sources.clone();
        sources.push(source);
        self.replace_sources(sources)
    }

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
