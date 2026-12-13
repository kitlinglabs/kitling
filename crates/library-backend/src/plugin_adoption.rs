//! Bringing the plugins a harness has installed into the Library on their own (auto-adoption),
//! and keeping them in step with the harness.
//!
//! A plugin the committed inventory finds enabled at user scope, from a git marketplace, with the
//! commit the harness installed ([`engine::plugin_provision::adoption_candidates`]), becomes a
//! marketplace source pinned to that commit, read from the harness's own files alone: the
//! catalog in its clone of the marketplace (at most one read per marketplace per run) and the
//! plugin's installed folder. Nothing is fetched and no git command runs. A git plugin whose
//! harness records no such commit is brought in by an update check instead
//! (`runtime::sources::adopt_awaiting_plugins`); one from any other marketplace is never brought
//! in, only counted ([`SqliteLibraryBackend::harness_plugins_report`]).
//!
//! It installs as a one-click install with permissions allowed (`allow_permissions: true`),
//! because the user already installed and trusted the plugin in their harness; a name the Library
//! already has with other content stays the user's (the member is skipped), and one with the same
//! content is linked or replaced, which loses nothing. Its marketplace is not followed
//! ([`InstallOrigin::HarnessPlugin`]), and the install counts as the source's first update check,
//! so the new source is not due for a network check at once. The harness's own plugin stays
//! installed: Kitling never writes its settings and never uninstalls it on its own; the user can,
//! with the harness's own command (`runtime::harness_cli`).
//!
//! Each plugin gets a `harness_plugin_adoptions` row. A plugin some source already follows (an
//! earlier Move into Kitling, or the same plugin in another harness) only gets its row. A row
//! whose source was removed declines the plugin, which is never brought in again.
//!
//! Afterwards:
//!
//! - **Updates.** When the harness installs another commit of a plugin whose source is still
//!   pinned to the commit the harness had (`harness_commit`), the source takes the harness's
//!   files as an update applied for the user, with Update automatically on: a member the user
//!   edited keeps its copy and the update waits on it. Once an update check moved the pin
//!   elsewhere, the harness's updates wait until it installs the pinned commit again, so a
//!   harness's older copy never takes the source back.
//! - **Uninstalled or turned off.** When an observation that read the harness's records no
//!   longer finds the plugin installed and enabled at user scope, its Resources stay in the
//!   Library and on every other harness, and that harness's user Target is excluded for each
//!   member ([`SqliteLibraryBackend::commit_plugins`]): Kitling does not start writing its own
//!   copy into the harness the plugin was just removed from. Installing or enabling the plugin
//!   again brings in nothing new and keeps the exclusion; the plugin provides the Target again,
//!   and Send there is the user's.
//!
//! Like [`super::plugin_move`], a run never fails on one plugin: each failure is logged and the
//! plugin is tried again on the next run, since candidates are found afresh each time. A run
//! brings in or updates at most [`MAX_ADOPTIONS_PER_RUN`] plugins and says whether more wait, so
//! a user write never waits behind a whole first pass.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::harness::HarnessId;
use domain::identifiers::UpstreamSourceId;
use domain::library::Project;
use domain::resource::Scope;
use domain::upstream::{ProposedSource, UpstreamName, UpstreamSnapshot, UpstreamSourceKind};
use engine::applications::OperationResult;
use engine::ids::LibraryId;
use engine::marketplace::{MarketplaceCatalog, PluginSource, plugin_location};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::one_click::{InstallChoices, one_click_members};
use engine::operation::OperationContext;
use engine::plugin_provision::{
    AdoptionCandidate, AwaitingPlugin, HarnessPluginSummary, HarnessPluginsReport,
    PluginAdoptionPass, PluginInventory, ProjectPlugin, UnfollowablePlugin, UnfollowableReason,
    UserPlugin, project_plugins, user_plugins,
};
use engine::upstream::{InstallOrigin, ReviewedUpstream, UpdateCheckWrite};
use storage::library_store::LibraryStore;
use storage::library_store::harness_plugin_adoptions::{
    FollowedPlugin, HarnessPluginAdoption, ProjectPluginAdoption,
};
use storage::library_store::upstream_sources::StoredUpstreamSource;

pub(crate) const MAX_ADOPTIONS_PER_RUN: usize = 4;

type Catalogs = HashMap<PathBuf, Option<MarketplaceCatalog>>;

fn update_due(row: &HarnessPluginAdoption, candidate: &AdoptionCandidate) -> bool {
    row.source_id.is_some() && row.harness_commit.as_ref() != Some(&candidate.commit)
}

fn follower<'a>(
    followed: &'a [FollowedPlugin],
    repository: &str,
    plugin: &str,
) -> Option<&'a FollowedPlugin> {
    followed.iter().find(|source| {
        source.plugin == plugin && source.repository.eq_ignore_ascii_case(repository)
    })
}

impl SqliteLibraryBackend {
    /// Commits a plugin observation, then records which adopted plugins its harness still
    /// installs and enables at user scope. Returns whether Resources must reconcile again
    /// ([`crate::plugin_cache::PluginCache::commit`]).
    ///
    /// The exclusions an uninstalled plugin leaves are written before this returns, so the
    /// reconciliation the observation asks for never delivers Kitling's copy into the harness
    /// the plugin was just removed from. A failure is logged: the plugin stays as it was
    /// recorded, and the next observation that reads the records tries again.
    pub(super) fn commit_plugins(
        &self,
        observation: Option<crate::plugin_cache::PluginObservation>,
    ) -> bool {
        let read = observation.is_some();
        let changed = self.plugins.commit(observation);
        if read && let Err(error) = self.record_plugin_presence() {
            tracing::warn!(%error, "could not record which harness plugins are installed");
        }
        changed
    }

    fn record_plugin_presence(&self) -> Result<(), SqliteLibraryBackendError> {
        let inventory = self.plugins.peek();
        let PluginInventory::Observed(observed) = &*inventory else {
            return Ok(());
        };
        let rows = self.with_index_store(|store| store.harness_plugin_adoptions())?;
        let mut targets = None;
        for row in rows {
            // A harness whose records could not be read says nothing about its plugins.
            if !observed.read.contains(&row.harness) {
                continue;
            }
            let present = observed
                .user_enabled
                .binary_search(&(row.harness, row.plugin_id.clone()))
                .is_ok();
            if present == row.present {
                continue;
            }
            if !present && let Some(source_id) = &row.source_id {
                let targets = targets.get_or_insert_with(|| {
                    harnesses::inventory::discover_targets(&[], &self.harness_environment)
                });
                let target_ids = targets
                    .iter()
                    .filter(|target| target.harness == row.harness && target.scope == Scope::User)
                    .map(|target| target.id.to_string())
                    .collect::<Vec<_>>();
                self.exclude_members(source_id, &target_ids)?;
                tracing::info!(
                    harness = %row.harness,
                    "a plugin brought into the Library left its harness; it stays everywhere else"
                );
            }
            self.with_index_store(|store| {
                store.record_harness_plugin_present(row.harness, &row.plugin_id, present)
            })?;
        }
        let project_rows = self.with_index_store(|store| store.project_plugin_adoptions())?;
        if !project_rows.is_empty() {
            let projects = self.with_index_store(|store| store.projects())?;
            for row in project_rows {
                if !observed.read.contains(&row.harness) {
                    continue;
                }
                let Some(project) = projects.iter().find(|project| project.id == row.project_id)
                else {
                    continue;
                };
                let project_path = Path::new(&project.path);
                let present = observed
                    .project_enabled
                    .iter()
                    .any(|(harness, plugin_id, path)| {
                        *harness == row.harness
                            && plugin_id == &row.plugin_id
                            && harnesses::filesystem::paths_equivalent(path, project_path)
                    })
                    || observed.members.iter().any(|member| {
                        member.user
                            && member.harness == row.harness
                            && format!("{}@{}", member.plugin, member.marketplace) == row.plugin_id
                    });
                if present == row.present {
                    continue;
                }
                if !present && let Some(source_id) = &row.source_id {
                    let project_targets = harnesses::inventory::discover_targets(
                        std::slice::from_ref(project),
                        &self.harness_environment,
                    );
                    let target_ids = project_targets
                        .iter()
                        .filter(|target| {
                            target.harness == row.harness
                                && target.scope == Scope::Project
                                && target.project_id.as_deref() == Some(row.project_id.as_str())
                        })
                        .map(|target| target.id.to_string())
                        .collect::<Vec<_>>();
                    self.exclude_members(source_id, &target_ids)?;
                    tracing::info!(
                        harness = %row.harness,
                        project_id = %row.project_id,
                        "a project plugin left its harness; it stays in the project's other harnesses"
                    );
                }
                self.with_index_store(|store| {
                    store.record_project_plugin_present(
                        row.harness,
                        &row.plugin_id,
                        &row.project_id,
                        present,
                    )
                })?;
            }
        }
        Ok(())
    }

    fn exclude_members(
        &self,
        source_id: &str,
        target_ids: &[String],
    ) -> Result<(), SqliteLibraryBackendError> {
        if target_ids.is_empty() {
            return Ok(());
        }
        let Some(source) = self.with_index_store(|store| store.upstream_source(source_id))? else {
            return Ok(());
        };
        for member in &source.members {
            self.with_index_store(|store| {
                store.exclude_delivery_targets(member.resource_id.as_str(), target_ids)
            })?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn adopt_plugins(
        &mut self,
        library: &LibraryId,
        update: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<PluginAdoptionPass>, SqliteLibraryBackendError> {
        if !self.plugins.is_observed() {
            return Ok(OperationResult::Completed(PluginAdoptionPass::default()));
        }
        let inventory = self.plugins.snapshot();
        let plugins = user_plugins(&inventory);
        let scoped = project_plugins(&inventory);
        if plugins.iter().all(|plugin| plugin.repository.is_none())
            && scoped.iter().all(|plugin| plugin.repository.is_none())
        {
            return Ok(OperationResult::Completed(PluginAdoptionPass::default()));
        }
        let rows = self.with_index_store(|store| store.harness_plugin_adoptions())?;
        let mut followed = self.with_index_store(|store| store.followed_plugins())?;
        let mut catalogs = Catalogs::new();
        let mut pass = PluginAdoptionPass::default();
        for plugin in &plugins {
            let Some(repository) = &plugin.repository else {
                continue;
            };
            let row = rows
                .iter()
                .find(|row| row.harness == plugin.harness && row.plugin_id == plugin.id());
            let Some(candidate) = plugin.local() else {
                // Only a check can bring it in; a source that follows it needs only the row.
                if row.is_none()
                    && let Some(source) = follower(&followed, repository, &plugin.plugin)
                {
                    self.record_adoption(plugin, &source.source_id)?;
                }
                continue;
            };
            if row.is_some_and(|row| !update || !update_due(row, &candidate)) {
                continue;
            }
            if pass.adopted + pass.updated == MAX_ADOPTIONS_PER_RUN {
                pass.remaining = true;
                break;
            }
            if operation.is_cancelled() {
                return Ok(OperationResult::Cancelled);
            }
            let outcome = match row {
                Some(row) => self
                    .update_locally(library, operation, row, &candidate, &mut catalogs)
                    .map(|updated| {
                        pass.updated += usize::from(updated);
                    }),
                None => self
                    .adopt(
                        library,
                        operation,
                        plugin,
                        &candidate,
                        &followed,
                        &mut catalogs,
                    )
                    .map(|source_id| {
                        if let Some(source_id) = source_id {
                            pass.adopted += 1;
                            followed.push(FollowedPlugin {
                                source_id,
                                repository: candidate.repository.clone(),
                                plugin: candidate.plugin.clone(),
                            });
                        }
                    }),
            };
            if let Err(error) = outcome {
                tracing::warn!(
                    %error,
                    harness = %candidate.harness,
                    "could not bring in or update a harness plugin; the next run tries again"
                );
            }
        }
        if !pass.remaining && scoped.iter().any(|plugin| plugin.repository.is_some()) {
            let (projects, trusted, project_rows) = self.with_index_store(|store| {
                Ok((
                    store.projects()?,
                    store.trusted_project_ids()?,
                    store.project_plugin_adoptions()?,
                ))
            })?;
            let trusted_projects: Vec<&Project> = projects
                .iter()
                .filter(|project| trusted.contains(&project.id))
                .collect();
            for plugin in &scoped {
                let Some(repository) = &plugin.repository else {
                    continue;
                };
                let Some(project) = trusted_projects.iter().find(|project| {
                    harnesses::filesystem::paths_equivalent(
                        &plugin.project_path,
                        Path::new(&project.path),
                    )
                }) else {
                    continue;
                };
                let row = project_rows.iter().find(|row| {
                    row.harness == plugin.harness
                        && row.plugin_id == plugin.id()
                        && row.project_id == project.id
                });
                let Some(candidate) = plugin.local() else {
                    if row.is_none()
                        && let Some(source) = follower(&followed, repository, &plugin.plugin)
                    {
                        if self.share_source_with_project(&source.source_id, &project.id)? {
                            pass.adopted += 1;
                        }
                        self.record_project_adoption(plugin, &project.id, &source.source_id)?;
                    }
                    continue;
                };
                if row.is_some_and(|row| !update || !project_update_due(row, &candidate)) {
                    continue;
                }
                if pass.adopted + pass.updated == MAX_ADOPTIONS_PER_RUN {
                    pass.remaining = true;
                    break;
                }
                if operation.is_cancelled() {
                    return Ok(OperationResult::Cancelled);
                }
                let outcome = match row {
                    Some(row) => self
                        .update_project_locally(library, operation, row, &candidate, &mut catalogs)
                        .map(|updated| {
                            pass.updated += usize::from(updated);
                        }),
                    None => self
                        .adopt_for_project(
                            library,
                            operation,
                            plugin,
                            &project.id,
                            &candidate,
                            &followed,
                            &mut catalogs,
                        )
                        .map(|adopted| match adopted {
                            ProjectAdoptOutcome::Installed(source_id) => {
                                pass.adopted += 1;
                                followed.push(FollowedPlugin {
                                    source_id,
                                    repository: candidate.repository.clone(),
                                    plugin: candidate.plugin.clone(),
                                });
                            }
                            ProjectAdoptOutcome::Shared => {
                                pass.adopted += 1;
                            }
                            ProjectAdoptOutcome::Unchanged => {}
                        }),
                };
                if let Err(error) = outcome {
                    tracing::warn!(
                        %error,
                        harness = %candidate.harness,
                        project_id = %project.id,
                        "could not bring in or update a project plugin; the next run tries again"
                    );
                }
            }
        }
        Ok(OperationResult::Completed(pass))
    }

    fn adopt(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        plugin: &UserPlugin,
        candidate: &AdoptionCandidate,
        followed: &[FollowedPlugin],
        catalogs: &mut Catalogs,
    ) -> Result<Option<String>, SqliteLibraryBackendError> {
        if let Some(source) = follower(followed, &candidate.repository, &candidate.plugin) {
            // Followed before this table existed (Move into Kitling), or by the same plugin in
            // another harness: the row is all that is missing. Nothing else changes.
            self.record_adoption(plugin, &source.source_id)?;
            return Ok(None);
        }
        let Ok(catalog_source) =
            ProposedSource::parse(&format!("https://{}", candidate.repository), None, None)
        else {
            skip(candidate, "its marketplace is not one Kitling can follow");
            return Ok(None);
        };
        let Some((kind, snapshot)) = read_candidate(candidate, &catalog_source, catalogs) else {
            return Ok(None);
        };
        let preview = self.upstream_install_preview(&kind, &snapshot, None)?;
        let choices = InstallChoices {
            allow_permissions: true,
            ..InstallChoices::default()
        };
        let members = match one_click_members(&preview, &choices) {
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
        self.record_adoption(plugin, &source_id)?;
        self.record_checked(&source_id, kind, &snapshot);
        Ok(Some(source_id))
    }

    #[allow(clippy::too_many_arguments)]
    fn adopt_for_project(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        plugin: &ProjectPlugin,
        project_id: &str,
        candidate: &AdoptionCandidate,
        followed: &[FollowedPlugin],
        catalogs: &mut Catalogs,
    ) -> Result<ProjectAdoptOutcome, SqliteLibraryBackendError> {
        if let Some(source) = follower(followed, &candidate.repository, &candidate.plugin) {
            let shared = self.share_source_with_project(&source.source_id, project_id)?;
            self.record_project_adoption(plugin, project_id, &source.source_id)?;
            return Ok(if shared {
                ProjectAdoptOutcome::Shared
            } else {
                ProjectAdoptOutcome::Unchanged
            });
        }
        let Ok(catalog_source) =
            ProposedSource::parse(&format!("https://{}", candidate.repository), None, None)
        else {
            skip(candidate, "its marketplace is not one Kitling can follow");
            return Ok(ProjectAdoptOutcome::Unchanged);
        };
        let Some((kind, snapshot)) = read_candidate(candidate, &catalog_source, catalogs) else {
            return Ok(ProjectAdoptOutcome::Unchanged);
        };
        let preview = self.upstream_install_preview(&kind, &snapshot, Some(project_id))?;
        let choices = InstallChoices {
            allow_permissions: true,
            ..InstallChoices::default()
        };
        let members = match one_click_members(&preview, &choices) {
            Ok(members) => members,
            Err(refusal) => {
                tracing::info!(
                    %refusal,
                    harness = %candidate.harness,
                    project_id,
                    "a project plugin was not brought in"
                );
                return Ok(ProjectAdoptOutcome::Unchanged);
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
                project_id: Some(project_id.to_owned()),
                origin: InstallOrigin::HarnessPlugin,
            }),
        };
        let execution = match self.execute_mutation(library, &mutation, &operation.ledger_step())? {
            OperationResult::Completed(execution) => execution,
            OperationResult::Cancelled => return Ok(ProjectAdoptOutcome::Unchanged),
        };
        let MutationOutcome::UpstreamCommitted { source_id, .. } = execution.outcome else {
            return Ok(ProjectAdoptOutcome::Unchanged);
        };
        let source_id = source_id.as_str().to_owned();
        self.record_project_adoption(plugin, project_id, &source_id)?;
        self.record_checked(&source_id, kind, &snapshot);
        Ok(ProjectAdoptOutcome::Installed(source_id))
    }

    fn share_source_with_project(
        &self,
        source_id: &str,
        project_id: &str,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let source_id = UpstreamSourceId::try_new(source_id.to_owned())
            .map_err(|error| SqliteLibraryBackendError::Authoring(error.into()))?;
        let assigned = storage::authoring::upstream::assign_upstream_source_to_project(
            &self.data_root,
            &source_id,
            project_id,
        )?;
        Ok(!assigned.is_empty())
    }

    fn update_project_locally(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        row: &ProjectPluginAdoption,
        candidate: &AdoptionCandidate,
        catalogs: &mut Catalogs,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let Some(source_id) = &row.source_id else {
            return Ok(false);
        };
        let Some(stored) =
            self.with_projection_index_store(|store| store.upstream_source(source_id))?
        else {
            return Ok(false);
        };
        if row.harness_commit.as_ref() != Some(&stored.pin.commit) {
            if stored.pin.commit == candidate.commit {
                self.record_project_commit(row, candidate)?;
            }
            return Ok(false);
        }
        let Some((kind, snapshot)) = read_update(&stored, candidate, catalogs) else {
            return Ok(false);
        };
        if snapshot.upstream_digest == stored.pin.upstream_digest {
            return Ok(false);
        }
        let plan = self.plan_upstream_update(&stored.id, &kind, &snapshot)?;
        if plan.pin != stored.pin {
            return Ok(false);
        }
        let reviews = match self.local_update_reviews(&plan)? {
            Ok(reviews) => reviews,
            Err(refusal) => {
                tracing::info!(
                    %refusal,
                    harness = %candidate.harness,
                    project_id = %row.project_id,
                    "a project plugin's update was not applied"
                );
                return Ok(false);
            }
        };
        let answers = engine::source_review::update_answers(&plan);
        let mutation = LibraryMutation::ResolveUpstream {
            source_id: stored.id.clone(),
            snapshot: Box::new(snapshot.clone()),
            members: answers.resolutions,
            reviewed: Box::new(ReviewedUpstream {
                kind: kind.clone(),
                base_pin: Some(plan.pin),
                commit: snapshot.commit.clone(),
                upstream_digest: snapshot.upstream_digest.clone(),
                members: reviews,
                request_id: None,
                project_id: None,
                origin: InstallOrigin::Reviewed,
            }),
        };
        match self.execute_mutation(library, &mutation, &operation.ledger_step())? {
            OperationResult::Completed(_) => {}
            OperationResult::Cancelled => return Ok(false),
        }
        self.record_project_commit(row, candidate)?;
        self.record_checked(source_id, kind, &snapshot);
        Ok(true)
    }

    fn update_locally(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        row: &HarnessPluginAdoption,
        candidate: &AdoptionCandidate,
        catalogs: &mut Catalogs,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let Some(source_id) = &row.source_id else {
            return Ok(false);
        };
        let Some(stored) =
            self.with_projection_index_store(|store| store.upstream_source(source_id))?
        else {
            return Ok(false);
        };
        if row.harness_commit.as_ref() != Some(&stored.pin.commit) {
            if stored.pin.commit == candidate.commit {
                self.record_commit(row, candidate)?;
            }
            return Ok(false);
        }
        let Some((kind, snapshot)) = read_update(&stored, candidate, catalogs) else {
            return Ok(false);
        };
        // The same files at another commit: the pin stays, as a check leaves it, and so does
        // the row, so the harness's next commit still updates from it.
        if snapshot.upstream_digest == stored.pin.upstream_digest {
            return Ok(false);
        }
        let plan = self.plan_upstream_update(&stored.id, &kind, &snapshot)?;
        if plan.pin != stored.pin {
            return Ok(false);
        }
        let reviews = match self.local_update_reviews(&plan)? {
            Ok(reviews) => reviews,
            Err(refusal) => {
                tracing::info!(%refusal, harness = %candidate.harness, "a harness plugin's update was not applied");
                return Ok(false);
            }
        };
        let answers = engine::source_review::update_answers(&plan);
        let mutation = LibraryMutation::ResolveUpstream {
            source_id: stored.id.clone(),
            snapshot: Box::new(snapshot.clone()),
            members: answers.resolutions,
            reviewed: Box::new(ReviewedUpstream {
                kind: kind.clone(),
                base_pin: Some(plan.pin),
                commit: snapshot.commit.clone(),
                upstream_digest: snapshot.upstream_digest.clone(),
                members: reviews,
                request_id: None,
                project_id: None,
                origin: InstallOrigin::Reviewed,
            }),
        };
        match self.execute_mutation(library, &mutation, &operation.ledger_step())? {
            OperationResult::Completed(_) => {}
            OperationResult::Cancelled => return Ok(false),
        }
        self.record_commit(row, candidate)?;
        self.record_checked(source_id, kind, &snapshot);
        Ok(true)
    }

    /// Reviews for a local harness plugin update: incoming permissions are approved because the
    /// user already installed the updated plugin in their harness, except on a `(path, kind)` the
    /// user explicitly declined.
    fn local_update_reviews(
        &self,
        plan: &engine::upstream::UpstreamUpdatePlan,
    ) -> Result<
        Result<Vec<engine::upstream::ReviewedMember>, engine::install_preview::InstallRefusal>,
        SqliteLibraryBackendError,
    > {
        let mut reviews = Vec::with_capacity(plan.members.len());
        for member in &plan.members {
            let incoming = match &member.incoming {
                Ok(incoming) => incoming,
                Err(refusal) => return Ok(Err(refusal.clone())),
            };
            let existing_declines = self.with_projection_index_store(|store| {
                store.file_declines(member.resource_id.as_str())
            })?;
            let mut allowed = Vec::new();
            let mut declined = Vec::new();
            for approval in incoming
                .decisions
                .iter()
                .flat_map(engine::install_preview::InstallDecision::approvals)
            {
                if existing_declines.iter().any(|existing| {
                    existing.path == approval.path && existing.kind == approval.kind
                }) {
                    declined.push(approval);
                } else {
                    allowed.push(approval);
                }
            }
            reviews.push(engine::upstream::ReviewedMember {
                upstream_path: member.upstream_path.clone(),
                review: engine::install_preview::ReviewedInstall {
                    bundle_digest: Some(incoming.bundle_digest.clone()),
                    allowed,
                    declined,
                    excluded_target_ids: Vec::new(),
                    request_id: None,
                    project_id: incoming.project_id.clone(),
                },
                choice: engine::upstream::MemberChoice::Install,
            });
        }
        Ok(Ok(reviews))
    }

    fn record_adoption(
        &self,
        plugin: &UserPlugin,
        source_id: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        let row = HarnessPluginAdoption {
            harness: plugin.harness,
            plugin_id: plugin.id(),
            repository: plugin.repository.clone().unwrap_or_default(),
            source_id: Some(source_id.to_owned()),
            harness_commit: plugin.commit.clone(),
            present: true,
        };
        self.with_index_store(|store| store.record_harness_plugin_adoption(&row))
            .map(|_| ())
    }

    fn record_commit(
        &self,
        row: &HarnessPluginAdoption,
        candidate: &AdoptionCandidate,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store.record_harness_plugin_commit(row.harness, &row.plugin_id, &candidate.commit)
        })
    }

    fn record_project_adoption(
        &self,
        plugin: &ProjectPlugin,
        project_id: &str,
        source_id: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        let row = ProjectPluginAdoption {
            harness: plugin.harness,
            plugin_id: plugin.id(),
            project_id: project_id.to_owned(),
            repository: plugin.repository.clone().unwrap_or_default(),
            source_id: Some(source_id.to_owned()),
            harness_commit: plugin.commit.clone(),
            present: true,
        };
        self.with_index_store(|store| store.record_project_plugin_adoption(&row))
            .map(|_| ())
    }

    fn record_project_commit(
        &self,
        row: &ProjectPluginAdoption,
        candidate: &AdoptionCandidate,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store.record_project_plugin_commit(
                row.harness,
                &row.plugin_id,
                &row.project_id,
                &candidate.commit,
            )
        })
    }

    /// Records the source as checked now at `snapshot`, which was read at the commit a harness
    /// installed: it waits for its daily check like any other rather than being fetched at
    /// once, and offers no update a check found before.
    fn record_checked(
        &self,
        source_id: &str,
        kind: UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
    ) {
        let checked = UpdateCheckWrite::Checked {
            checked_at_ms: storage::library_store::file_approvals::now_ms(),
            base_pin: snapshot.pin(),
            kind,
            outcome: Ok(None),
        };
        if let Err(error) =
            self.with_index_store(|store| store.record_update_check(source_id, &checked))
        {
            tracing::warn!(%error, "could not record a harness plugin's source as checked");
        }
    }

    pub(super) fn harness_plugins_report(
        &self,
        automatic_checks: bool,
    ) -> Result<HarnessPluginsReport, SqliteLibraryBackendError> {
        let inventory = self.plugins.peek();
        let unread = match inventory.as_ref() {
            engine::plugin_provision::PluginInventory::Observed(observed) => {
                observed.unread.clone()
            }
            engine::plugin_provision::PluginInventory::NotObserved => Vec::new(),
        };
        let plugins = user_plugins(&inventory);
        if plugins.is_empty() {
            return Ok(HarnessPluginsReport {
                unread,
                ..HarnessPluginsReport::default()
            });
        }
        let rows = self.with_projection_index_store(LibraryStore::harness_plugin_adoptions)?;
        let followed = self.with_projection_index_store(LibraryStore::followed_plugins)?;
        let mut harnesses = BTreeMap::<HarnessId, HarnessPluginSummary>::new();
        let mut awaiting_check = Vec::new();
        for plugin in &plugins {
            let summary = harnesses.entry(plugin.harness).or_default();
            let row = rows
                .iter()
                .find(|row| row.harness == plugin.harness && row.plugin_id == plugin.id());
            let reason = match (&plugin.repository, row) {
                (None, _) => Some(UnfollowableReason::NoRepository),
                (Some(_), Some(row)) => {
                    summary.in_library += usize::from(row.source_id.is_some());
                    None
                }
                (Some(repository), None) => {
                    if follower(&followed, repository, &plugin.plugin).is_some() {
                        summary.in_library += 1;
                        None
                    } else if plugin.local().is_some() {
                        // The next adoption run brings it in.
                        None
                    } else if automatic_checks {
                        awaiting_check.push(AwaitingPlugin {
                            repository: repository.clone(),
                            plugin: plugin.plugin.clone(),
                        });
                        None
                    } else {
                        Some(UnfollowableReason::NoCommit)
                    }
                }
            };
            if let Some(reason) = reason {
                summary.unfollowable.push(UnfollowablePlugin {
                    plugin: plugin.plugin.clone(),
                    marketplace: plugin.marketplace.clone(),
                    reason,
                });
            }
        }
        awaiting_check.sort();
        awaiting_check.dedup();
        Ok(HarnessPluginsReport {
            harnesses: harnesses.into_iter().collect(),
            awaiting_check,
            unread,
        })
    }

    pub(super) fn harness_plugin_copies(
        &self,
    ) -> Result<Vec<(UpstreamSourceId, AdoptionCandidate)>, SqliteLibraryBackendError> {
        let inventory = self.plugins.peek();
        let plugins = user_plugins(&inventory);
        let scoped = project_plugins(&inventory);
        if plugins.is_empty() && scoped.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self.with_projection_index_store(LibraryStore::harness_plugin_adoptions)?;
        let mut copies: Vec<(UpstreamSourceId, AdoptionCandidate)> = Vec::new();
        for row in rows {
            let Some(source_id) = &row.source_id else {
                continue;
            };
            if copies.iter().any(|(id, _)| id.as_str() == source_id) {
                continue;
            }
            let Some(candidate) = plugins
                .iter()
                .find(|plugin| plugin.harness == row.harness && plugin.id() == row.plugin_id)
                .and_then(UserPlugin::local)
            else {
                continue;
            };
            let Some(stored) =
                self.with_projection_index_store(|store| store.upstream_source(source_id))?
            else {
                continue;
            };
            if stored.pin.commit == candidate.commit {
                copies.push((stored.id, candidate));
            }
        }
        if !scoped.is_empty() {
            let (projects, project_rows) = self.with_projection_index_store(|store| {
                Ok((store.projects()?, store.project_plugin_adoptions()?))
            })?;
            for row in project_rows {
                let Some(source_id) = &row.source_id else {
                    continue;
                };
                if copies.iter().any(|(id, _)| id.as_str() == source_id) {
                    continue;
                }
                let Some(project) = projects.iter().find(|project| project.id == row.project_id)
                else {
                    continue;
                };
                let Some(candidate) = scoped
                    .iter()
                    .find(|plugin| {
                        plugin.harness == row.harness
                            && plugin.id() == row.plugin_id
                            && harnesses::filesystem::paths_equivalent(
                                &plugin.project_path,
                                Path::new(&project.path),
                            )
                    })
                    .and_then(ProjectPlugin::local)
                else {
                    continue;
                };
                let Some(stored) =
                    self.with_projection_index_store(|store| store.upstream_source(source_id))?
                else {
                    continue;
                };
                if stored.pin.commit == candidate.commit {
                    copies.push((stored.id, candidate));
                }
            }
        }
        Ok(copies)
    }
}

enum ProjectAdoptOutcome {
    Installed(String),
    Shared,
    Unchanged,
}

fn project_update_due(row: &ProjectPluginAdoption, candidate: &AdoptionCandidate) -> bool {
    row.source_id.is_some() && row.harness_commit.as_ref() != Some(&candidate.commit)
}
fn skip(candidate: &AdoptionCandidate, reason: &str) {
    tracing::info!(
        reason,
        harness = %candidate.harness,
        "a harness plugin was not brought in or updated"
    );
}

/// The source `stored` as `candidate`'s harness now has it: its catalog entry in the harness's
/// clone, read from the repository the source already uses, and the installed files. `None`
/// (logged) when the catalog moved the plugin to another repository or the files can't be read.
fn read_update(
    stored: &StoredUpstreamSource,
    candidate: &AdoptionCandidate,
    catalogs: &mut Catalogs,
) -> Option<(UpstreamSourceKind, UpstreamSnapshot)> {
    let UpstreamSourceKind::Marketplace {
        catalog,
        location: stored_location,
        ..
    } = &stored.kind
    else {
        return None;
    };
    let (kind, snapshot) = read_candidate(candidate, catalog, catalogs)?;
    let UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location,
        definition,
    } = kind
    else {
        return None;
    };
    if location.url.identity() != stored_location.url.identity() {
        skip(candidate, "its marketplace moved it to another repository");
        return None;
    }
    let kind = UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location: ProposedSource {
            url: stored_location.url.clone(),
            ..location
        },
        definition,
    };
    Some((kind, snapshot))
}

/// The source `candidate` is, from the marketplace `catalog_source`, and its files, read from
/// the harness's own copies: the catalog in its marketplace clone and its installed folder,
/// pinned to the commit the harness installed. `None` (logged) when it can't be read from them.
fn read_candidate(
    candidate: &AdoptionCandidate,
    catalog_source: &ProposedSource,
    catalogs: &mut Catalogs,
) -> Option<(UpstreamSourceKind, UpstreamSnapshot)> {
    let Ok(plugin) = UpstreamName::parse(&candidate.plugin) else {
        skip(candidate, "its name is not one Kitling can follow");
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
        skip(candidate, "its marketplace catalog could not be read");
        return None;
    };
    // A plugin its catalog no longer lists is recorded as the catalog's own folder, as one
    // brought in from Claude Code's copy is (`runtime::sources::preview_installed_plugin`).
    let (source, definition) = catalog
        .plugin(&plugin)
        .map_or((&PluginSource::Folder(None), None), |entry| {
            (&entry.source, entry.definition.as_ref())
        });
    let location = match plugin_location(catalog_source, &candidate.commit, source) {
        Ok(location) => location,
        Err(reason) => {
            skip(candidate, &reason);
            return None;
        }
    };
    // A catalog chooses this URL, not the user: never one on the user's own network.
    if location.url.is_private_address() && location.url.host() != catalog_source.url.host() {
        skip(candidate, "a private network address");
        return None;
    }
    let copy = match harnesses::folder_import::read_installed_plugin(
        &candidate.folder,
        definition.map(domain::upstream::PluginDefinition::as_str),
    ) {
        Ok(copy) => copy,
        Err(error) => {
            skip(candidate, &error.to_string());
            return None;
        }
    };
    let snapshot = match UpstreamSnapshot::new(candidate.commit.clone(), copy.files) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            skip(candidate, &error.message);
            return None;
        }
    };
    let kind = UpstreamSourceKind::Marketplace {
        catalog: catalog_source.clone(),
        plugin,
        location,
        definition: definition.cloned(),
    };
    Some((kind, snapshot))
}
