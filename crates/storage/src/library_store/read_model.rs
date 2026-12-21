//! Library read model, project summaries, global instructions, and indexed resource pages.

use super::SqliteResultExt as _;
use super::authority_metadata::{installation_attention, installed_target_count};
use super::operations::{operation_count, running_operations};
use super::{
    AwaitedDelivery, GLOBAL_INSTRUCTION_SQL_RESOURCES, LibraryAttention, LibraryReadModel,
    LibraryResourcePage, LibraryStore, MAX_ATTENTION_NAMES, MAX_GLOBAL_INSTRUCTION_ENTRIES,
    MAX_RECOVERY_SUMMARIES, OperationLedgerState, RecoveryOperationSummary, resource_index,
    usize_from_i64,
};
use crate::LibraryError;
use domain::{harness::HarnessId, resource::SourceStatus};
use engine::{
    queries::ResourcePageRequest,
    read_models::{MAX_PROJECT_SUMMARIES, ProjectFolder, ProjectSummary},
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
        // What the prefix renames: Skills, Agents and Commands of the person's own. A marketplace
        // plugin's members keep their plugin's name.
        let own_item_count = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM resources
                 WHERE resources.kind != 'instruction'
                   AND resources.id NOT IN (
                       SELECT members.resource_id
                       FROM upstream_members AS members
                       JOIN upstream_sources AS sources ON sources.source_id = members.source_id
                       WHERE sources.kind = 'marketplace')",
                [],
                |row| row.get::<_, i64>(0),
            )
            .context("count own items")?;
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
            own_item_count: usize_from_i64(own_item_count, "own item count")?,
            installed_target_count,
            attention_count: attention.count,
            attention_names: attention.names,
            attention_resource_count: attention.resource_count,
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
        Ok(projects
            .iter()
            .map(|project| ProjectSummary {
                needs_trust: needing_trust.contains(&project.id),
                trusted: trusted.contains(&project.id),
                ..ProjectSummary::from_project(
                    project,
                    ProjectFolder::observe(Path::new(&project.path)),
                )
            })
            .collect())
    }

    fn global_instruction_entries(
        &self,
    ) -> Result<Vec<engine::read_models::GlobalInstructionEntry>, LibraryError> {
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
                    source.scope == domain::resource::Scope::User
                        && source.status != SourceStatus::Missing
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
            Ok(engine::read_models::GlobalInstructionEntry {
                bundle_digest: resource.bundle_digest.to_string(),
                id: resource.id.to_string(),
                filename,
                harnesses,
            })
        })
        .collect()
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
        resource_index::read(self, request, active_harnesses)
    }
}
