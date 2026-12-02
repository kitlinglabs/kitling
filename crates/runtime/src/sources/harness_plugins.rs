//! Harness plugins as the Library sees them (auto-adoption), and the ones an update check
//! brings in.
//!
//! The adoption run (`library_backend`'s `plugin_adoption`) brings a plugin in from its
//! harness's own files when the harness records the commit it installed. A plugin from a git
//! marketplace whose harness records none (Claude Code installs without `gitCommitSha`, every
//! Codex plugin) is brought in here instead, from its marketplace, once per check pass, and only
//! with Harness checks on: it is the one part of adoption that reaches the network.

use domain::trust::remote_text;
use domain::upstream::{ProposedSource, UpstreamName};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::one_click::{InstallChoices, one_click_members};
use engine::plugin_provision::{AwaitingPlugin, HarnessPluginsReport};
use engine::upstream::{
    InstallOrigin, ReviewedUpstream, UpdateCheckWrite, UpstreamAnswer, UpstreamQuery,
};

use super::{
    Catalogs, SourceError, preview_plugin, read_upstream, record_update_check, unexpected,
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
/// and installed through `submit` (the app's write path) with the one-click defaults and its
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
    let members = one_click_members(&preview.preview, &InstallChoices::default())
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
