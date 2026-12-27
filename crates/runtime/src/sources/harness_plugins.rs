//! Harness plugins as the Library sees them (auto-adoption), what each one brought in left
//! out, and the ones an update check brings in.
//!
//! The adoption run (`library_backend`'s `plugin_adoption`) brings a plugin in from its
//! harness's own files when the harness records the commit it installed. A plugin from a git
//! marketplace whose harness records none (Claude Code installs without `gitCommitSha`, every
//! Codex plugin) is brought in here instead, from its marketplace, once per check pass, and only
//! with Harness checks on: it is the one part of adoption that reaches the network. Like the
//! adoption run, it waits for the person to confirm Setup.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use domain::identifiers::UpstreamSourceId;
use domain::resource::ResourceKind;
use domain::trust::remote_text;
use domain::upstream::{
    PluginDefinition, ProposedSource, UpstreamFile, UpstreamName, UpstreamSnapshot,
    UpstreamSourceKind,
};
use engine::marketplace::NotImported;
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::one_click::{InstallChoices, one_click_members};
use engine::plugin_provision::{AwaitingPlugin, HarnessPluginsReport};
use engine::upstream::{
    InstallOrigin, ReviewedMember, ReviewedUpstream, UPDATE_CHECK_INTERVAL_MS, UpdateCheckWrite,
    UpstreamAnswer, UpstreamQuery,
};
use harnesses::capabilities::added_permissions;
use harnesses::marketplace::plugin::plugin_member_files;
use harnesses::trust_flags::file_capabilities;

use super::{
    Catalogs, GitPreview, SourceError, SourceErrorKind, preview_plugin, read_upstream,
    record_update_check, source_status,
};
use crate::errors::CommandFailure;
use crate::git::sources::{Caller, GitSources};
use crate::library::LibraryRuntime;
use crate::preferences::adoption_settings;

/// What Kitling did with the plugins the harnesses load at user scope, as last observed.
///
/// It says how many each harness's Library follows, the ones it can't follow and why, and the
/// ones the next update check brings in. Reads no harness file. Only the app asks.
pub fn harness_plugins(runtime: &LibraryRuntime) -> Result<HarnessPluginsReport, CommandFailure> {
    let settings = adoption_settings(runtime.harness_environment().home_dir());
    match read_upstream(
        runtime,
        UpstreamQuery::HarnessPlugins {
            automatic_checks: settings.automatic_checks,
        },
    )? {
        UpstreamAnswer::HarnessPlugins(report) => Ok(report),
        _ => Err(CommandFailure::unexpected("the harness plugins")),
    }
}

/// When each plugin that could not be brought in was last tried, by repository and name.
///
/// Kept in memory: a relaunch tries each again.
#[derive(Debug, Default)]
pub struct FailedPlugins(Mutex<HashMap<(String, String), i64>>);

impl FailedPlugins {
    fn lock(&self) -> MutexGuard<'_, HashMap<(String, String), i64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn waits(&self, plugin: &AwaitingPlugin, now_ms: i64) -> bool {
        self.lock()
            .get(&(plugin.repository.clone(), plugin.plugin.clone()))
            .is_some_and(|at| now_ms.saturating_sub(*at) < UPDATE_CHECK_INTERVAL_MS)
    }

    fn record(&self, plugin: &AwaitingPlugin, now_ms: i64) {
        self.lock()
            .insert((plugin.repository.clone(), plugin.plugin.clone()), now_ms);
    }
}

/// Brings in each plugin that only an update check can (see the module docs), returning how
/// many it brought in.
///
/// Each is read from its marketplace (one catalog read per marketplace, one fetch per plugin)
/// and installed through `submit` (the app's write path) with its marketplace not followed, as
/// the adoption run installs one, and counts as checked now. The marketplace can be newer than
/// what the harness installed, so only the permissions an installed copy already has are
/// allowed; the rest are declined.
/// Nothing happens until Setup is confirmed, nor unless bringing in plugins and Harness checks
/// are both on. A plugin that fails is logged and tried again a day later, as its files are
/// downloaded anew each time; one that could not be reached is tried again on the next pass. A
/// cancelled pass stops between plugins.
pub fn adopt_awaiting_plugins(
    runtime: &LibraryRuntime,
    git: &GitSources,
    now_ms: i64,
    caller: Caller<'_>,
    failed: &FailedPlugins,
    submit: impl Fn(LibraryMutation) -> Result<MutationOutcome, CommandFailure>,
) -> Result<usize, CommandFailure> {
    let settings = adoption_settings(runtime.harness_environment().home_dir());
    if !runtime.harness_configuration().is_confirmed()
        || !settings.adopt
        || !settings.automatic_checks
    {
        return Ok(0);
    }
    let report = harness_plugins(runtime)?;
    let mut catalogs = Catalogs::default();
    let mut adopted = 0;
    for awaiting in &report.awaiting_check {
        if caller.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        if failed.waits(awaiting, now_ms) {
            continue;
        }
        match adopt(
            runtime,
            git,
            now_ms,
            caller,
            &mut catalogs,
            awaiting,
            &submit,
        ) {
            Ok(true) => adopted += 1,
            Ok(false) => {}
            Err(error) => {
                if !matches!(
                    error.kind(),
                    SourceErrorKind::Offline | SourceErrorKind::MissingGit
                ) {
                    failed.record(awaiting, now_ms);
                }
                tracing::info!(
                    %error,
                    "a harness plugin could not be brought in from its marketplace"
                );
            }
        }
    }
    if adopted > 0 {
        // The adoption run records the harness's row for each, as for a plugin a source
        // already followed.
        crate::execution::log_rejected_admission(
            runtime.scheduler().enqueue_plugin_adoption(),
            "plugin_adoption_after_check",
        );
    }
    Ok(adopted)
}

fn adopt(
    runtime: &LibraryRuntime,
    git: &GitSources,
    now_ms: i64,
    caller: Caller<'_>,
    catalogs: &mut Catalogs,
    awaiting: &AwaitingPlugin,
    submit: &impl Fn(LibraryMutation) -> Result<MutationOutcome, CommandFailure>,
) -> Result<bool, SourceError> {
    let (Ok(catalog), Ok(plugin)) = (
        ProposedSource::parse(&format!("https://{}", awaiting.repository), None, None),
        UpstreamName::parse(&awaiting.plugin),
    ) else {
        return Err(SourceError::Unsupported);
    };
    let marketplace = catalogs.read(git, &catalog, caller)?;
    let preview = preview_plugin(runtime, git, marketplace, &plugin, None, caller)?;
    let choices = InstallChoices {
        allow_permissions: true,
        ..InstallChoices::default()
    };
    let mut members = one_click_members(&preview.preview, &choices)
        .map_err(|refusal| SourceError::Library(remote_text(&refusal.to_string())))?;
    decline_new_permissions(&mut members, &preview, &installed_files(awaiting, &preview));
    let snapshot = (*preview.snapshot).clone();
    let MutationOutcome::UpstreamCommitted { source_id, .. } =
        submit(LibraryMutation::InstallFromUpstream {
            kind: preview.kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            reviewed: Box::new(ReviewedUpstream {
                kind: preview.kind.clone(),
                base_pin: None,
                commit: snapshot.commit.clone(),
                upstream_digest: snapshot.upstream_digest.clone(),
                members,
                request_id: None,
                project_id: None,
                origin: InstallOrigin::HarnessPlugin,
            }),
        })?
    else {
        return Ok(false);
    };
    // Read at the marketplace's newest commit just now: the source waits for its daily check.
    record_update_check(
        runtime,
        &source_id,
        UpdateCheckWrite::Checked {
            checked_at_ms: now_ms,
            base_pin: snapshot.pin(),
            kind: preview.kind,
            outcome: Ok(None),
        },
    )?;
    Ok(true)
}

/// The files of each installed copy of `awaiting` that can be read.
fn installed_files(awaiting: &AwaitingPlugin, preview: &GitPreview) -> Vec<Vec<UpstreamFile>> {
    let definition = match &preview.kind {
        UpstreamSourceKind::Marketplace { definition, .. } => definition.as_ref(),
        _ => None,
    };
    awaiting
        .folders
        .iter()
        .filter_map(|folder| {
            harnesses::folder_import::read_installed_plugin(
                folder,
                definition.map(PluginDefinition::as_str),
            )
            .inspect_err(|error| {
                tracing::info!(%error, "could not read an awaiting plugin's installed copy");
            })
            .ok()
        })
        .map(|copy| copy.files)
        .collect()
}

/// Declines each file's permissions unless one of the `installed` copies has them all in the
/// same file of the same member.
fn decline_new_permissions(
    members: &mut [ReviewedMember],
    preview: &GitPreview,
    installed: &[Vec<UpstreamFile>],
) {
    for member in members {
        let path = member.upstream_path.as_ref();
        let Some(Ok(incoming)) = preview
            .preview
            .members
            .iter()
            .find(|incoming| incoming.upstream_path.as_ref() == path)
            .map(|incoming| &incoming.preview)
        else {
            continue;
        };
        let fetched = plugin_member_files(&preview.snapshot.files, path);
        let copies: Vec<_> = installed
            .iter()
            .map(|files| plugin_member_files(files, path))
            .collect();
        let review = &mut member.review;
        let (allowed, declined) =
            std::mem::take(&mut review.allowed)
                .into_iter()
                .partition(|approval| {
                    file_at(&fetched, &approval.path).is_some_and(|fetched| {
                        copies
                            .iter()
                            .filter_map(|copy| file_at(copy, &approval.path))
                            .any(|installed| adds_no_permission(incoming.kind, installed, fetched))
                    })
                });
        review.allowed = allowed;
        review.declined.extend::<Vec<_>>(declined);
    }
}

fn file_at<'a>(files: &'a [UpstreamFile], path: &str) -> Option<&'a UpstreamFile> {
    files.iter().find(|file| file.path == path)
}

fn adds_no_permission(
    kind: ResourceKind,
    installed: &UpstreamFile,
    fetched: &UpstreamFile,
) -> bool {
    // An agent or command is its one file; a skill's own is SKILL.md in any case.
    let entrypoint =
        if kind == ResourceKind::Skill && !fetched.path.eq_ignore_ascii_case("SKILL.md") {
            "SKILL.md"
        } else {
            fetched.path.as_str()
        };
    let capabilities =
        |file: &UpstreamFile| file_capabilities(kind, entrypoint, &file.path, &file.content);
    installed.content == fetched.content
        || added_permissions(&capabilities(installed), &capabilities(fetched))
            .is_some_and(|added| added.is_empty())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessPluginSource {
    pub source_id: UpstreamSourceId,
    /// The plugin's members whose name a Resource of the user's already has with other content,
    /// by name: the user's was kept and the member left out. Untrusted text.
    pub kept: Vec<String>,
    pub not_imported: Vec<NotImported>,
}

/// What each plugin Kitling brought in from a harness left out.
///
/// Each is read from the harness's own installed copy while it is the version the source
/// holds; a source that left nothing out is not listed. Reads only those local copies, never
/// the network.
pub fn harness_plugin_sources(
    runtime: &LibraryRuntime,
) -> Result<Vec<HarnessPluginSource>, CommandFailure> {
    let UpstreamAnswer::HarnessPluginCopies(copies) =
        read_upstream(runtime, UpstreamQuery::HarnessPluginCopies)?
    else {
        return Err(CommandFailure::unexpected("the harness plugin copies"));
    };
    let mut sources = Vec::new();
    for (source_id, copy) in copies {
        let status = source_status(runtime, &source_id)?;
        let UpstreamSourceKind::Marketplace { definition, .. } = &status.source.kind else {
            continue;
        };
        let read = match harnesses::folder_import::read_installed_plugin(
            &copy.folder,
            definition.as_ref().map(PluginDefinition::as_str),
        ) {
            Ok(read) => read,
            Err(error) => {
                tracing::info!(%error, "could not read a brought-in plugin's installed copy");
                continue;
            }
        };
        let Ok(snapshot) = UpstreamSnapshot::new(copy.commit, read.files) else {
            continue;
        };
        // Only the files the source holds say what it left out.
        if snapshot.upstream_digest != status.source.pin.upstream_digest {
            continue;
        }
        let UpstreamAnswer::PreviewInstall(preview) = read_upstream(
            runtime,
            UpstreamQuery::PreviewInstall {
                kind: status.source.kind.clone(),
                snapshot: Box::new(snapshot),
                project_id: None,
            },
        )?
        else {
            return Err(CommandFailure::unexpected("a preview"));
        };
        let kept = preview
            .members
            .iter()
            .filter(|member| {
                !status
                    .members
                    .iter()
                    .any(|followed| followed.upstream_path == member.upstream_path)
            })
            .filter_map(|member| member.preview.as_ref().ok())
            .filter(|member| member.name_taken && !member.same_files)
            .map(|member| member.name.clone())
            .collect::<Vec<_>>();
        let not_imported = read.contents.not_imported;
        if !kept.is_empty() || !not_imported.is_empty() {
            sources.push(HarnessPluginSource {
                source_id,
                kept,
                not_imported,
            });
        }
    }
    Ok(sources)
}
