//! Bringing the plugins a harness has installed into the Library on their own (auto-adoption).
//!
//! A plugin the committed inventory finds enabled at user scope, from a git marketplace, with the
//! commit the harness installed ([`engine::plugin_provision::adoption_candidates`]), becomes a
//! marketplace source pinned to that commit, read from the harness's own files alone: the
//! catalog in its clone of the marketplace (at most one read per marketplace per run) and the
//! plugin's installed folder. Nothing is fetched and no git command runs.
//!
//! It installs as a one-click install with the defaults ([`InstallChoices::default`]): every
//! permission is declined, so the harness asks before each tool; a name the Library already has
//! with other content stays the user's (the member is skipped), and one with the same content is
//! linked or replaced, which loses nothing. Its marketplace is not followed
//! ([`InstallOrigin::HarnessPlugin`]), and the install counts as the source's first update check,
//! so the new source is not due for a network check at once. The harness's own plugin stays
//! installed: Kitling never uninstalls it or writes its settings.
//!
//! Each plugin gets a `harness_plugin_adoptions` row. A plugin some source already follows (an
//! earlier Move into Kitling) only gets its row. A row whose source was removed declines the
//! plugin, which is never brought in again.
//!
//! Like [`super::plugin_move`], a run never fails on one plugin: each failure is logged and the
//! plugin is tried again on the next run, since candidates are found afresh each time. A run
//! brings in at most [`MAX_ADOPTIONS_PER_RUN`] plugins and says whether more wait, so a user
//! write never waits behind a whole first pass.

use std::collections::HashMap;
use std::path::PathBuf;

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::upstream::{ProposedSource, UpstreamName, UpstreamSnapshot, UpstreamSourceKind};
use engine::applications::OperationResult;
use engine::ids::LibraryId;
use engine::marketplace::{MarketplaceCatalog, PluginSource, plugin_location};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::one_click::{InstallChoices, one_click_members};
use engine::operation::OperationContext;
use engine::plugin_provision::{AdoptionCandidate, PluginAdoptionPass, adoption_candidates};
use engine::upstream::{InstallOrigin, ReviewedUpstream, UpdateCheckWrite};
use storage::library_store::harness_plugin_adoptions::{FollowedPlugin, HarnessPluginAdoption};

/// Most plugins one run brings in; [`PluginAdoptionPass::remaining`] asks for another run.
pub const MAX_ADOPTIONS_PER_RUN: usize = 4;

/// The catalog each marketplace clone holds, read at most once a run; `None` when unreadable.
type Catalogs = HashMap<PathBuf, Option<MarketplaceCatalog>>;

impl SqliteLibraryBackend {
    /// Brings in the plugins the committed inventory offers, up to [`MAX_ADOPTIONS_PER_RUN`].
    pub(super) fn adopt_plugins(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<PluginAdoptionPass>, SqliteLibraryBackendError> {
        if !self.plugins.is_observed() {
            return Ok(OperationResult::Completed(PluginAdoptionPass::default()));
        }
        let candidates = adoption_candidates(&self.plugins.snapshot());
        if candidates.is_empty() {
            return Ok(OperationResult::Completed(PluginAdoptionPass::default()));
        }
        let rows = self.with_index_store(|store| store.harness_plugin_adoptions())?;
        let mut followed = self.with_index_store(|store| store.followed_plugins())?;
        let mut catalogs = Catalogs::new();
        let mut pass = PluginAdoptionPass::default();
        for candidate in candidates {
            if rows
                .iter()
                .any(|row| row.harness == candidate.harness && row.plugin_id == candidate.id())
            {
                continue;
            }
            if pass.adopted == MAX_ADOPTIONS_PER_RUN {
                pass.remaining = true;
                break;
            }
            if operation.is_cancelled() {
                return Ok(OperationResult::Cancelled);
            }
            match self.adopt(library, operation, &candidate, &followed, &mut catalogs) {
                Ok(Some(source_id)) => {
                    pass.adopted += 1;
                    followed.push(FollowedPlugin {
                        source_id,
                        repository: candidate.repository.clone(),
                        plugin: candidate.plugin.clone(),
                    });
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    %error,
                    harness = %candidate.harness,
                    "could not bring in a harness plugin; the next run tries again"
                ),
            }
        }
        Ok(OperationResult::Completed(pass))
    }

    /// Brings in one candidate, or records the source that already follows it. Returns the new
    /// source that follows it, or `None` when nothing was installed.
    fn adopt(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        candidate: &AdoptionCandidate,
        followed: &[FollowedPlugin],
        catalogs: &mut Catalogs,
    ) -> Result<Option<String>, SqliteLibraryBackendError> {
        if let Some(source) = followed.iter().find(|source| {
            source.plugin == candidate.plugin
                && source
                    .repository
                    .eq_ignore_ascii_case(&candidate.repository)
        }) {
            // Followed before this table existed (Move into Kitling), or by the same plugin in
            // another harness: the row is all that is missing. Nothing else changes.
            self.record_adoption(candidate, &source.source_id)?;
            return Ok(None);
        }
        let Some((kind, snapshot)) = read_candidate(candidate, catalogs) else {
            return Ok(None);
        };
        let preview = self.upstream_install_preview(&kind, &snapshot, None)?;
        let members = match one_click_members(&preview, &InstallChoices::default()) {
            Ok(members) => members,
            Err(refusal) => {
                tracing::info!(%refusal, harness = %candidate.harness, "a harness plugin was not brought in");
                return Ok(None);
            }
        };
        let mutation = LibraryMutation::InstallFromUpstream {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            reviewed: Box::new(ReviewedUpstream {
                kind: kind.clone(),
                base_pin: None,
                commit: snapshot.commit.clone(),
                upstream_digest: snapshot.upstream_digest.clone(),
                members,
                request_id: None,
                project_id: None,
                origin: InstallOrigin::HarnessPlugin,
            }),
        };
        let execution = match self.execute_mutation(library, &mutation, &operation.ledger_step())? {
            OperationResult::Completed(execution) => execution,
            OperationResult::Cancelled => return Ok(None),
        };
        let MutationOutcome::UpstreamCommitted { source_id, .. } = execution.outcome else {
            return Ok(None);
        };
        let source_id = source_id.as_str().to_owned();
        self.record_adoption(candidate, &source_id)?;
        // The source was read at the commit the harness installed: it counts as checked now, so
        // it waits for its daily check like any other rather than being fetched at once.
        let checked = UpdateCheckWrite::Checked {
            checked_at_ms: storage::library_store::file_approvals::now_ms(),
            base_pin: snapshot.pin(),
            kind,
            outcome: Ok(None),
        };
        if let Err(error) =
            self.with_index_store(|store| store.record_update_check(&source_id, &checked))
        {
            tracing::warn!(%error, "could not record a brought-in plugin as checked");
        }
        Ok(Some(source_id))
    }

    fn record_adoption(
        &self,
        candidate: &AdoptionCandidate,
        source_id: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        let row = HarnessPluginAdoption {
            harness: candidate.harness,
            plugin_id: candidate.id(),
            repository: candidate.repository.clone(),
            source_id: Some(source_id.to_owned()),
            harness_commit: Some(candidate.commit.clone()),
            present: true,
        };
        self.with_index_store(|store| store.record_harness_plugin_adoption(&row))
            .map(|_| ())
    }
}

/// The source `candidate` becomes and its files, read from the harness's own copies: the
/// catalog in its marketplace clone and its installed folder, pinned to the commit the harness
/// installed. `None` (logged) when it can't be brought in from them.
fn read_candidate(
    candidate: &AdoptionCandidate,
    catalogs: &mut Catalogs,
) -> Option<(UpstreamSourceKind, UpstreamSnapshot)> {
    let skip = |reason: &str| {
        tracing::info!(
            reason,
            harness = %candidate.harness,
            "a harness plugin was not brought in"
        );
    };
    let (Ok(catalog_source), Ok(plugin)) = (
        ProposedSource::parse(&format!("https://{}", candidate.repository), None, None),
        UpstreamName::parse(&candidate.plugin),
    ) else {
        skip("its marketplace or name is not one Kitling can follow");
        return None;
    };
    let catalog = catalogs
        .entry(candidate.marketplace_clone.clone())
        .or_insert_with(|| {
            harnesses::plugins::read_clone_catalog(
                &candidate.marketplace_clone,
                &catalog_source.url.identity(),
            )
            .inspect_err(|error| {
                tracing::info!(%error, harness = %candidate.harness, "could not read a marketplace clone's catalog");
            })
            .ok()
            .map(|(catalog, _)| catalog)
        });
    let Some(catalog) = catalog.as_ref() else {
        skip("its marketplace catalog could not be read");
        return None;
    };
    // A plugin its catalog no longer lists is recorded as the catalog's own folder, as one
    // brought in from Claude Code's copy is (`runtime::sources::preview_installed_plugin`).
    let (source, definition) = catalog
        .plugin(&plugin)
        .map_or((&PluginSource::Folder(None), None), |entry| {
            (&entry.source, entry.definition.as_ref())
        });
    let location = match plugin_location(&catalog_source, &candidate.commit, source) {
        Ok(location) => location,
        Err(reason) => {
            skip(&reason);
            return None;
        }
    };
    // A catalog chooses this URL, not the user: never one on the user's own network.
    if location.url.is_private_address() && location.url.host() != catalog_source.url.host() {
        skip("a private network address");
        return None;
    }
    let copy = match harnesses::folder_import::read_installed_plugin(
        &candidate.folder,
        definition.map(domain::upstream::PluginDefinition::as_str),
    ) {
        Ok(copy) => copy,
        Err(error) => {
            skip(&error.to_string());
            return None;
        }
    };
    let snapshot = match UpstreamSnapshot::new(candidate.commit.clone(), copy.files) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            skip(&error.message);
            return None;
        }
    };
    let kind = UpstreamSourceKind::Marketplace {
        catalog: catalog_source,
        plugin,
        location,
        definition: definition.cloned(),
    };
    Some((kind, snapshot))
}
