//! Library read model, project summaries, global instructions, and indexed resource pages.

use super::SqliteResultExt as _;
use super::authority_metadata::{installation_attention, installed_target_count};
use super::instruction_files::SupersededInstructionFiles;
use super::operations::{operation_count, running_operations};
use super::{
    AwaitedDelivery, GLOBAL_INSTRUCTION_SQL_RESOURCES, LibraryAttention, LibraryReadModel,
    LibraryResourcePage, LibraryStore, MAX_ATTENTION_NAMES, MAX_GLOBAL_INSTRUCTION_ENTRIES,
    MAX_RECOVERY_SUMMARIES, OperationLedgerState, RecoveryOperationSummary, resource_index,
    usize_from_i64,
};
use crate::LibraryError;
use domain::{
    harness::HarnessId,
    resource::{Scope, SourceStatus},
};
use engine::{
    queries::ResourcePageRequest,
    read_models::{MAX_PROJECT_SUMMARIES, ProjectSummary},
};
use rusqlite::params;
use std::path::Path;

impl LibraryStore {
    pub fn read_model(
        &mut self,
        awaited: &AwaitedDelivery,
        active_harnesses: Option<&[HarnessId]>,
    ) -> Result<LibraryReadModel, LibraryError> {
        let _span = tracing::debug_span!("storage.read_model").entered();
        self.ensure_library_ready()?;
        // What the Library lists: global instructions show above the list, not in it.
        let resource_count = self
            .connection
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM resources
                     WHERE resources.kind != 'instruction' OR NOT {GLOBAL_INSTRUCTION_SQL_RESOURCES}"
                ),
                [],
                |row| row.get::<_, i64>(0),
            )
            .context("count listed resources")?;
        let installed_target_count = installed_target_count(&self.connection, active_harnesses)?;
        let recovery_operations = self
            .operations(Some(OperationLedgerState::RecoveryRequired))?
            .into_iter()
            .take(MAX_RECOVERY_SUMMARIES)
            .map(RecoveryOperationSummary::from)
            .collect::<Vec<_>>();
        let attention = self.counted_attention(awaited, active_harnesses)?;
        let projects = self.project_summaries()?;
        let global_instructions = self.global_instruction_entries()?;
        let running_operations = running_operations(&self.connection, MAX_RECOVERY_SUMMARIES)?;
        let (tags, untagged_count) = self.tag_summaries()?;
        Ok(LibraryReadModel {
            resource_count: usize_from_i64(resource_count, "indexed resource count")?,
            installed_target_count,
            attention_count: attention.count,
            attention_names: attention.names,
            attention_resource_count: attention.resource_count,
            attention_resource: attention.only_resource,
            awaiting_delivery_count: attention.awaiting_delivery_count,
            projects,
            global_instructions,
            recovery_operations,
            running_operations,
            tags,
            untagged_count,
        })
    }

    pub fn attention(
        &mut self,
        awaited: &AwaitedDelivery,
        active_harnesses: Option<&[HarnessId]>,
    ) -> Result<LibraryAttention, LibraryError> {
        self.ensure_library_ready()?;
        self.counted_attention(awaited, active_harnesses)
    }

    fn counted_attention(
        &self,
        awaited: &AwaitedDelivery,
        active_harnesses: Option<&[HarnessId]>,
    ) -> Result<LibraryAttention, LibraryError> {
        let mut attention = installation_attention(
            &self.connection,
            awaited,
            active_harnesses,
            MAX_ATTENTION_NAMES,
        )?;
        attention.count = attention.count.saturating_add(operation_count(
            &self.connection,
            OperationLedgerState::RecoveryRequired,
        )?);
        Ok(attention)
    }

    fn project_summaries(&self) -> Result<Vec<ProjectSummary>, LibraryError> {
        let mut projects = self.projects()?;
        projects.truncate(MAX_PROJECT_SUMMARIES);
        if projects.is_empty() {
            return Ok(Vec::new());
        }
        let needing_trust = self.projects_needing_trust()?;
        let trusted = self.trusted_project_ids()?;
        let folders = engine::folder_access::observe_all(
            &projects
                .iter()
                .map(|project| Path::new(&project.path))
                .collect::<Vec<_>>(),
        );
        Ok(projects
            .iter()
            .zip(folders)
            .map(|(project, folder)| ProjectSummary {
                needs_trust: needing_trust.contains(&project.id),
                trusted: trusted.contains(&project.id),
                ..ProjectSummary::from_project(project, folder)
            })
            .collect())
    }

    fn global_instruction_entries(
        &self,
    ) -> Result<Vec<engine::read_models::GlobalInstructionEntry>, LibraryError> {
        let superseded = self.superseded_instruction_files()?;
        super::query_vec(
            &self.connection,
            &format!(
                "SELECT id, payload_json FROM resources
                 WHERE kind = 'instruction'
                   AND {GLOBAL_INSTRUCTION_SQL_RESOURCES}
                 ORDER BY name COLLATE NOCASE ASC, id ASC
                 LIMIT ?1",
            ),
            params![MAX_GLOBAL_INSTRUCTION_ENTRIES],
            "query global instruction entries",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .into_iter()
        .map(|(id, payload)| {
            let resource =
                Self::decode_required_resource_payload(&id, Some(&payload), "global instruction")?;
            let user_sources = resource
                .sources
                .iter()
                .filter(|source| {
                    source.scope == Scope::User
                        && source.status != SourceStatus::Missing
                        && !superseded.holds(&id, source.harness, Scope::User, &source.real_path)
                })
                .collect::<Vec<_>>();
            let mut harnesses = Vec::new();
            for source in &user_sources {
                if !harnesses.contains(&source.harness) {
                    harnesses.push(source.harness);
                }
            }
            let filename = user_sources
                .iter()
                .find_map(|source| {
                    Path::new(&source.logical_path)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .filter(|name| !name.is_empty())
                })
                .or_else(|| {
                    resource.instruction.as_ref().and_then(|instruction| {
                        instruction.relative_path.as_deref().and_then(|path| {
                            Path::new(path)
                                .file_name()
                                .and_then(|name| name.to_str())
                                .filter(|name| !name.is_empty())
                        })
                    })
                })
                .unwrap_or(&resource.name)
                .to_owned();
            if let Some(harness) = resource
                .instruction
                .as_ref()
                .and_then(|instruction| instruction.harness)
                && !harnesses.contains(&harness)
            {
                harnesses.push(harness);
            }
            let delivered_as = self.delivered_file_names(&id, &superseded)?;
            for (harness, _) in &delivered_as {
                if !harnesses.contains(harness) {
                    harnesses.push(*harness);
                }
            }
            Ok(engine::read_models::GlobalInstructionEntry {
                bundle_digest: resource.bundle_digest.to_string(),
                id: resource.id.to_string(),
                filename,
                harnesses,
                delivered_as,
            })
        })
        .collect()
    }

    /// The harnesses whose user folder holds a copy Kitling delivered of the Resource, and what
    /// the file is called there.
    fn delivered_file_names(
        &self,
        resource_id: &str,
        superseded: &SupersededInstructionFiles,
    ) -> Result<Vec<(HarnessId, String)>, LibraryError> {
        let delivered = super::query_vec(
            &self.connection,
            "SELECT harness, artifact_root FROM installations
             WHERE resource_id = ?1 AND scope = 'user'
               AND status NOT IN ('missing', 'not-installed')
             ORDER BY harness ASC, artifact_root ASC",
            params![resource_id],
            "query harnesses an instruction is delivered to",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut names = Vec::with_capacity(delivered.len());
        for (harness, path) in delivered {
            let harness = super::stored_harness(&harness)?;
            if superseded.holds(resource_id, harness, Scope::User, &path) {
                continue;
            }
            let name = Path::new(&path)
                .file_name()
                .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned());
            names.push((harness, name));
        }
        Ok(names)
    }

    /// Executes the indexed collection request used by the engine Interface.
    ///
    /// Activity-aware sorts aggregate and order the complete filtered collection before
    /// pagination; name sorting pages matching IDs first so enrichment is bounded to the page.
    pub fn indexed_resource_page(
        &mut self,
        request: &ResourcePageRequest,
        active_harnesses: Option<&[HarnessId]>,
    ) -> Result<LibraryResourcePage, LibraryError> {
        self.indexed_resource_page_with_names_taken(request, active_harnesses, &[])
    }

    /// [`Self::indexed_resource_page`], counting and filtering by `names_taken`: the ids of the
    /// Resources a harness has something else in the place of, which no table holds.
    pub fn indexed_resource_page_with_names_taken(
        &mut self,
        request: &ResourcePageRequest,
        active_harnesses: Option<&[HarnessId]>,
        names_taken: &[String],
    ) -> Result<LibraryResourcePage, LibraryError> {
        resource_index::read(self, request, active_harnesses, names_taken)
    }
}
