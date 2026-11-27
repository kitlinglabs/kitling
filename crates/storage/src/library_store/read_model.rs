//! Library read model, project summaries, global instructions, and indexed resource pages.

use super::authority_metadata::{attention_resources, authority_status_counts};
use super::operations::{operation_count, running_operations};
use super::{
    GLOBAL_INSTRUCTION_SQL_RESOURCES, LibraryReadModel, LibraryResourcePage, LibraryStore,
    MAX_ATTENTION_NAMES, MAX_GLOBAL_INSTRUCTION_ENTRIES, MAX_RECOVERY_SUMMARIES,
    OperationLedgerState, RecoveryOperationSummary, resource_index, sqlite_error, usize_from_i64,
};
use crate::LibraryError;
use domain::resource::SourceStatus;
use engine::{
    queries::ResourcePageRequest,
    read_models::{MAX_PROJECT_SUMMARIES, ProjectFolder, ProjectSummary},
};
use rusqlite::params;
use std::path::Path;

impl LibraryStore {
    /// Returns compact status counts from the indexed metadata without opening canonical files.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the import or indexed count queries cannot complete.
    pub fn read_model(&mut self) -> Result<LibraryReadModel, LibraryError> {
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
            .map_err(|source| sqlite_error("count listed resources", source))?;
        let (installed_target_count, persisted_attention_count) =
            authority_status_counts(&self.connection)?;
        let recovery_operations = self
            .operations(Some(OperationLedgerState::RecoveryRequired))?
            .into_iter()
            .take(MAX_RECOVERY_SUMMARIES)
            .map(RecoveryOperationSummary::from)
            .collect::<Vec<_>>();
        let attention_count = persisted_attention_count.saturating_add(operation_count(
            &self.connection,
            OperationLedgerState::RecoveryRequired,
        )?);
        let (attention_names, attention_resource_count) =
            attention_resources(&self.connection, MAX_ATTENTION_NAMES)?;
        let projects = self.project_summaries()?;
        let global_instructions = self.global_instruction_entries()?;
        let running_operations = running_operations(&self.connection, MAX_RECOVERY_SUMMARIES)?;
        Ok(LibraryReadModel {
            resource_count: usize_from_i64(resource_count, "indexed resource count")?,
            installed_target_count,
            attention_count,
            attention_names,
            attention_resource_count,
            projects,
            global_instructions,
            recovery_operations,
            running_operations,
        })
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
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT id, payload_json FROM resources
                 WHERE kind = 'instruction'
                   AND {GLOBAL_INSTRUCTION_SQL_RESOURCES}
                 ORDER BY name COLLATE NOCASE ASC, id ASC
                 LIMIT ?1",
            ))
            .map_err(|source| sqlite_error("prepare global instruction entries", source))?;
        let rows = statement
            .query_map(params![MAX_GLOBAL_INSTRUCTION_ENTRIES], |row| {
                let id = row.get::<_, String>(0)?;
                let payload = row.get::<_, String>(1)?;
                Ok((id, payload))
            })
            .map_err(|source| sqlite_error("query global instruction entries", source))?;
        rows.map(|row| {
            let (id, payload) =
                row.map_err(|source| sqlite_error("decode global instruction entry", source))?;
            let resource =
                Self::decode_resource_payload(&id, Some(&payload))?.ok_or_else(|| {
                    LibraryError::Invalid(format!("global instruction {id} has no payload"))
                })?;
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
    ///
    /// # Errors
    ///
    /// Returns a storage error when filters are invalid or the indexed query cannot complete.
    pub fn indexed_resource_page(
        &mut self,
        request: &ResourcePageRequest,
    ) -> Result<LibraryResourcePage, LibraryError> {
        resource_index::read(self, request)
    }
}
