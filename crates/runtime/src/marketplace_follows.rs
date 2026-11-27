//! Followed marketplaces: reading and writing the
//! follows, and the daily read of each followed catalog that offers new plugins.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use domain::upstream::ProposedSource;
use engine::commands::{CommandResult, LibraryCommand};
use engine::marketplace_follow::{FollowedMarketplace, MarketplaceFollowWrite};
use engine::operation::Actor;
use engine::upstream::{UpstreamAnswer, UpstreamQuery};

use crate::errors::CommandFailure;
use crate::git::sources::{Caller, GitSources};
use crate::library::LibraryRuntime;
use crate::sources::{read_marketplace, read_upstream, source_statuses, unexpected};

/// The marketplaces the Library follows, oldest first.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn followed_marketplaces(
    runtime: &LibraryRuntime,
) -> Result<Vec<FollowedMarketplace>, CommandFailure> {
    match read_upstream(runtime, UpstreamQuery::FollowedMarketplaces)? {
        UpstreamAnswer::FollowedMarketplaces(followed) => Ok(followed),
        _ => Err(unexpected("followed marketplaces")),
    }
}

/// Records one follow write as the app.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn record_marketplace_follow(
    runtime: &LibraryRuntime,
    write: MarketplaceFollowWrite,
) -> Result<(), CommandFailure> {
    let generation = runtime.coordinator().current_generation()?;
    match runtime.execute_direct(
        LibraryCommand::RecordMarketplaceFollow { generation, write },
        Actor::app(),
    )? {
        CommandResult::MarketplaceFollowRecorded {} => Ok(()),
        _ => Err(unexpected("a marketplace follow")),
    }
}

/// New plugins a followed marketplace lists, to tell the user about.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewPlugins {
    pub catalog: ProposedSource,
    /// Plugin names, untrusted text.
    pub names: Vec<String>,
}

/// Reads each due followed catalog and returns the marketplaces with new plugins to tell about.
///
/// What each catalog lists is recorded, and so is each notification returned (at most one a
/// day per marketplace). Nothing is installed. A catalog that cannot be read is skipped until
/// the next pass; a cancelled pass stops between catalogs.
///
/// # Errors
///
/// Returns the Library's failure to read or record.
pub fn check_followed(
    runtime: &LibraryRuntime,
    git: &GitSources,
    now_ms: i64,
    caller: Caller<'_>,
) -> Result<Vec<NewPlugins>, CommandFailure> {
    for followed in followed_marketplaces(runtime)? {
        if caller.cancel.load(Ordering::Relaxed) {
            break;
        }
        if !followed.is_due(now_ms) {
            continue;
        }
        match read_marketplace(git, &followed.catalog, caller) {
            Ok(marketplace) => record_marketplace_follow(
                runtime,
                MarketplaceFollowWrite::Checked {
                    catalog: followed.catalog.clone(),
                    at_ms: now_ms,
                    commit: marketplace.commit,
                    plugins: marketplace
                        .catalog
                        .plugins
                        .iter()
                        .map(|plugin| plugin.name.as_str().to_owned())
                        .collect(),
                },
            )?,
            Err(error) => {
                tracing::info!(
                    marketplace = %followed.catalog.url.identity(),
                    %error,
                    "could not read a followed marketplace"
                );
            }
        }
    }
    let sources = source_statuses(runtime)?;
    let kinds: Vec<_> = sources.iter().map(|status| &status.source.kind).collect();
    let mut offers = Vec::new();
    for followed in followed_marketplaces(runtime)? {
        if !followed.may_notify(now_ms) {
            continue;
        }
        let installed: BTreeSet<&str> = followed.installed_from(kinds.iter().copied());
        let names: Vec<String> = followed
            .new_plugins(&installed)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if names.is_empty() {
            continue;
        }
        let recorded = record_marketplace_follow(
            runtime,
            MarketplaceFollowWrite::Notified {
                catalog: followed.catalog.clone(),
                at_ms: now_ms,
            },
        );
        match recorded {
            Ok(()) => offers.push(NewPlugins {
                catalog: followed.catalog,
                names,
            }),
            Err(failure) => {
                tracing::warn!(error = %failure.detail, "could not record a notification");
            }
        }
    }
    Ok(offers)
}

/// The team plugins the Project at `project` enables in its committed Claude Code settings.
#[must_use]
pub fn team_plugins(project: &std::path::Path) -> Vec<engine::marketplace::TeamPlugin> {
    harnesses::plugins::team_plugins(project)
}
