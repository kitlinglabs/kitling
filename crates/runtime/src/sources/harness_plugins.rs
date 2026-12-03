//! Harness plugins as the Library sees them (auto-adoption), what each one brought in left
//! out, and the ones an update check brings in.
//!
//! The adoption run (`library_backend`'s `plugin_adoption`) brings a plugin in from its
//! harness's own files when the harness records the commit it installed. A plugin from a git
//! marketplace whose harness records none (Claude Code installs without `gitCommitSha`, every
//! Codex plugin) is brought in here instead, from its marketplace, once per check pass, and only
//! with Harness checks on: it is the one part of adoption that reaches the network.

use domain::identifiers::UpstreamSourceId;
use domain::trust::remote_text;
use domain::upstream::{
    PluginDefinition, ProposedSource, UpstreamName, UpstreamSnapshot, UpstreamSourceKind,
};
use engine::marketplace::NotImported;
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::one_click::{InstallChoices, one_click_members};
use engine::plugin_provision::{AwaitingPlugin, HarnessPluginsReport};
use engine::upstream::{
    InstallOrigin, ReviewedUpstream, UpdateCheckWrite, UpstreamAnswer, UpstreamQuery,
};

use super::{
    Catalogs, SourceError, preview_plugin, read_upstream, record_update_check, source_status,
    unexpected,
};
use crate::errors::CommandFailure;
use crate::git::sources::{Caller, GitSources};
use crate::library::LibraryRuntime;
use crate::preferences::adoption_settings;

/// What Kitling did with the plugins the harnesses load at user scope, as last observed.
///
/// It says how many each harness's Library follows, the ones it can't follow and why, and the
/// ones the next update check brings in. Reads no harness file. Only the app asks.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn harness_plugins(runtime: &LibraryRuntime) -> Result<HarnessPluginsReport, CommandFailure> {
    let settings = adoption_settings(runtime.harness_environment().home_dir());
    match read_upstream(
        runtime,
        UpstreamQuery::HarnessPlugins {
            automatic_checks: settings.automatic_checks,
        },
    )? {
        UpstreamAnswer::HarnessPlugins(report) => Ok(report),
        _ => Err(unexpected("the harness plugins")),
    }
}

/// Brings in each plugin that only an update check can (see the module docs), returning how
/// many it brought in.
///
/// Each is read from its marketplace (one catalog read per marketplace, one fetch per plugin)
/// and installed through `submit` (the app's write path) with permissions allowed and its
/// marketplace not followed, as the adoption run installs one, and counts as checked now.
/// Nothing happens unless bringing in plugins and Harness checks are both on. A plugin that
/// fails is logged and tried again on the next pass; a cancelled pass stops between plugins.
///
/// # Errors
///
/// Returns the Library's failure to read the plugins.
pub fn adopt_awaiting_plugins(
    runtime: &LibraryRuntime,
    git: &GitSources,
    now_ms: i64,
    caller: Caller<'_>,
    submit: impl Fn(LibraryMutation) -> Result<MutationOutcome, CommandFailure>,
) -> Result<usize, CommandFailure> {
    let settings = adoption_settings(runtime.harness_environment().home_dir());
    if !settings.adopt || !settings.automatic_checks {
        return Ok(0);
    }
    let report = harness_plugins(runtime)?;
    let mut catalogs = Catalogs::default();
    let mut adopted = 0;
    for awaiting in &report.awaiting_check {
        if caller.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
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
            Err(error) => tracing::info!(
                %error,
                "a harness plugin could not be brought in from its marketplace; the next pass tries again"
            ),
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

/// Brings in `awaiting` from its marketplace. Returns whether a source was installed.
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
    let members = one_click_members(&preview.preview, &choices)
        .map_err(|refusal| SourceError::Library(remote_text(&refusal.to_string())))?;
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

/// What a plugin Kitling brought in from a harness left out, as its source's row in Settings ›
/// Sources says it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessPluginSource {
    pub source_id: UpstreamSourceId,
    /// The plugin's members whose name a Resource of the user's already has with other content,
    /// by name: the user's was kept and the member left out. Untrusted text.
    pub kept: Vec<String>,
    /// The parts of the plugin Kitling does not bring (hooks, MCP servers, …), which stay with
    /// the harness.
    pub not_imported: Vec<NotImported>,
}

/// What each plugin Kitling brought in from a harness left out.
///
/// Each is read from the harness's own installed copy while it is the version the source
/// holds; a source that left nothing out is not listed. Reads only those local copies, never
/// the network.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn harness_plugin_sources(
    runtime: &LibraryRuntime,
) -> Result<Vec<HarnessPluginSource>, CommandFailure> {
    let UpstreamAnswer::HarnessPluginCopies(copies) =
        read_upstream(runtime, UpstreamQuery::HarnessPluginCopies)?
    else {
        return Err(unexpected("the harness plugin copies"));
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
            return Err(unexpected("a preview"));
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
